//! How the space is split, without anything that is drawn in it.

use std::cmp::Ordering;

use gpui::Axis;

/// Binary tree of splits. Generic so that its geometry can be tested alone.
pub(super) enum Node<T> {
    Leaf(T),
    /// `ratio` is the share of the first child.
    Split {
        axis: Axis,
        ratio: f32,
        children: Box<[Node<T>; 2]>,
    },
}

/// Part of the whole area, in fractions of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Area {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) w: f32,
    pub(super) h: f32,
}

pub(super) const WHOLE: Area = Area { x: 0., y: 0., w: 1., h: 1. };

impl Area {
    fn split(self, axis: Axis, ratio: f32) -> [Self; 2] {
        let Self { x, y, w, h } = self;
        match axis {
            Axis::Horizontal => [
                Self { w: w * ratio, ..self },
                Self { x: x + w * ratio, w: w * (1. - ratio), ..self },
            ],
            Axis::Vertical => [
                Self { h: h * ratio, ..self },
                Self { y: y + h * ratio, h: h * (1. - ratio), ..self },
            ],
        }
    }
}

/// A border that can be dragged; `path` leads to its split.
#[derive(Clone)]
pub(super) struct Divider {
    pub(super) path: Vec<usize>,
    pub(super) axis: Axis,
    pub(super) ratio: f32,
    pub(super) area: Area,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub(super) fn axis(self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Up | Self::Down => Axis::Vertical,
        }
    }

    /// The side of a pane nearest to a point, given in fractions of the pane.
    pub(super) fn nearest(x: f32, y: f32) -> Self {
        let sides = [(x, Self::Left), (1. - x, Self::Right), (y, Self::Up), (1. - y, Self::Down)];
        let nearest = sides.into_iter().min_by(|a, b| a.0.total_cmp(&b.0));
        nearest.map_or(Self::Right, |(_, side)| side)
    }
}

impl<T: Clone + PartialEq> Node<T> {
    pub(super) fn leaves(&self, area: Area, out: &mut Vec<(T, Area)>) {
        match self {
            Self::Leaf(leaf) => out.push((leaf.clone(), area)),
            Self::Split { axis, ratio, children } => {
                for (child, area) in children.iter().zip(area.split(*axis, *ratio)) {
                    child.leaves(area, out);
                }
            }
        }
    }

    pub(super) fn dividers(&self, area: Area, path: &mut Vec<usize>, out: &mut Vec<Divider>) {
        let Self::Split { axis, ratio, children } = self else { return };
        out.push(Divider { path: path.clone(), axis: *axis, ratio: *ratio, area });
        for (i, (child, area)) in children.iter().zip(area.split(*axis, *ratio)).enumerate() {
            path.push(i);
            child.dividers(area, path, out);
            path.pop();
        }
    }

    pub(super) fn set_ratio(&mut self, path: &[usize], new: f32) {
        let Self::Split { ratio, children, .. } = self else { return };
        match path {
            [] if new.is_finite() => *ratio = new.clamp(0.1, 0.9),
            [] => {}
            [first, rest @ ..] => children[*first].set_ratio(rest, new),
        }
    }

    /// Puts `new` on that side of a leaf. Without such a leaf nothing changes and `new` stays.
    pub(super) fn insert(self, target: &T, side: Direction, new: &mut Option<Self>) -> Self {
        match self {
            Self::Leaf(leaf) if leaf == *target => {
                let Some(new) = new.take() else { return Self::Leaf(leaf) };
                let children = match side {
                    Direction::Left | Direction::Up => [new, Self::Leaf(leaf)],
                    Direction::Right | Direction::Down => [Self::Leaf(leaf), new],
                };
                Self::Split { axis: side.axis(), ratio: 0.5, children: Box::new(children) }
            }
            Self::Leaf(_) => self,
            Self::Split { axis, ratio, children } => Self::Split {
                axis,
                ratio,
                children: Box::new(children.map(|c| c.insert(target, side, new))),
            },
        }
    }

    /// The tree without a leaf; its sibling takes the space.
    pub(super) fn remove(self, target: &T) -> Option<Self> {
        match self {
            Self::Leaf(leaf) => (leaf != *target).then_some(Self::Leaf(leaf)),
            Self::Split { axis, ratio, children } => {
                let [a, b] = *children;
                match (a.remove(target), b.remove(target)) {
                    (Some(a), Some(b)) => {
                        Some(Self::Split { axis, ratio, children: Box::new([a, b]) })
                    }
                    (a, b) => a.or(b),
                }
            }
        }
    }
}

/// The nearest leaf in a direction that overlaps the current one sideways.
pub(super) fn neighbor<T: Clone + PartialEq>(
    leaves: &[(T, Area)],
    from: &T,
    direction: Direction,
) -> Option<T> {
    let (_, a) = leaves.iter().find(|(leaf, _)| leaf == from)?;
    let overlap = |start: f32, len: f32, other: f32, other_len: f32| {
        (start + len).min(other + other_len) - start.max(other)
    };
    let candidates = leaves.iter().filter_map(|(leaf, b)| {
        let (distance, shared) = match direction {
            Direction::Left => (a.x - (b.x + b.w), overlap(a.y, a.h, b.y, b.h)),
            Direction::Right => (b.x - (a.x + a.w), overlap(a.y, a.h, b.y, b.h)),
            Direction::Up => (a.y - (b.y + b.h), overlap(a.x, a.w, b.x, b.w)),
            Direction::Down => (b.y - (a.y + a.h), overlap(a.x, a.w, b.x, b.w)),
        };
        // Rounded, so that equally distant panes compare equal.
        let distance = (distance * 1000.).round();
        (distance >= 0. && shared > 0.001).then_some((leaf, (distance, -shared)))
    });
    candidates
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal))
        .map(|(leaf, _)| leaf.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaves(node: &Node<u8>) -> Vec<(u8, Area)> {
        let mut out = vec![];
        node.leaves(WHOLE, &mut out);
        out
    }

    /// 1 on the left; 2 above 3 on the right.
    fn sample() -> Node<u8> {
        split(split(Node::Leaf(1), 1, Direction::Right, 2), 2, Direction::Down, 3)
    }

    fn split(node: Node<u8>, target: u8, side: Direction, new: u8) -> Node<u8> {
        node.insert(&target, side, &mut Some(Node::Leaf(new)))
    }

    #[test]
    fn joins_whole_trees_on_any_side() {
        let mut tree = Some(sample());
        let joined = Node::Leaf(4).insert(&4, Direction::Left, &mut tree);
        assert!(tree.is_none());
        let order: Vec<u8> = leaves(&joined).into_iter().map(|(leaf, _)| leaf).collect();
        assert_eq!(order, [1, 2, 3, 4]);
        let above = leaves(&split(Node::Leaf(1), 1, Direction::Up, 2));
        assert_eq!(above[0], (2, Area { h: 0.5, ..WHOLE }));
        let mut lost = Some(Node::Leaf(9));
        Node::Leaf(1).insert(&7, Direction::Up, &mut lost);
        assert!(lost.is_some());

        assert_eq!(Direction::nearest(0.1, 0.4), Direction::Left);
        assert_eq!(Direction::nearest(0.6, 0.95), Direction::Down);
    }

    #[test]
    fn splits_resizes_and_removes() {
        let mut tree = sample();
        assert_eq!(leaves(&tree)[2], (3, Area { x: 0.5, y: 0.5, w: 0.5, h: 0.5 }));
        tree.set_ratio(&[1], 0.25);
        tree.set_ratio(&[], 0.0);
        let all = leaves(&tree);
        assert_eq!(all[0].1.w, 0.1);
        assert_eq!((all[1].1.h, all[2].1.y), (0.25, 0.25));

        let tree = tree.remove(&1).unwrap();
        assert_eq!(leaves(&tree)[0], (2, Area { h: 0.25, ..WHOLE }));
        let tree = tree.remove(&2).unwrap();
        assert_eq!(leaves(&tree), [(3, WHOLE)]);
        assert!(tree.remove(&3).is_none());
    }

    #[test]
    fn finds_neighbors() {
        let all = leaves(&sample());
        assert_eq!(neighbor(&all, &1, Direction::Right), Some(2));
        assert_eq!(neighbor(&all, &3, Direction::Up), Some(2));
        assert_eq!(neighbor(&all, &3, Direction::Left), Some(1));
        assert_eq!(neighbor(&all, &1, Direction::Left), None);
        // A tall pane further away is not preferred.
        let row = split(split(Node::Leaf(1), 1, Direction::Right, 2), 2, Direction::Right, 3);
        let row = leaves(&split(row, 2, Direction::Down, 4));
        assert_eq!(neighbor(&row, &1, Direction::Right), Some(2));
        assert_eq!(neighbor(&row, &3, Direction::Left), Some(2));
        assert_eq!(neighbor(&all, &1, Direction::Down), None);
    }
}
