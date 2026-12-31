//! Google Cloud page: projects on the left, the machines of one on the right.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, KeyDownEvent, ScrollHandle, SharedString, Window, div, prelude::*, px,
};

use crate::app::Services;
use crate::core::gcloud::{Instance, Machine, NotUsed, Project};
use crate::core::hosts::{Data, Host};
use crate::core::ssh::{Address, Plan, Target, runtime};
use crate::module::{PageView, Room, ServerPage, ToolView};
use crate::tasks;
use crate::ui::icons::Icon;
use crate::ui::menu::{choice_row, step};
use crate::ui::text_field::{Changed, Submitted, TextField};
use crate::ui::theme;
use crate::ui::widgets::{
    GAP, MARGIN, button, cell, dot, empty_message, error_text, list_heading, page_body,
    page_header, panel, quiet, quiet_text, side_panel, table_header, table_row, tile, tooltip,
};
use crate::ui::words::{self, capitalize};

/// Projects opened last, kept in a file of its own as it is not worth syncing.
const RECENT_FILE: &str = "google-cloud.json";
const MAX_RECENT: usize = 5;

/// What to open on a machine.
#[derive(Clone, Copy, PartialEq)]
pub enum Open {
    Terminal,
    Page(ServerPage),
}

pub enum CloudEvent {
    Open {
        what: Open,
        name: String,
        plan: Plan,
    },
    /// A machine was added to the list of servers.
    Added,
}

/// Narrower tables leave out the zones.
const WIDE: f32 = 440. + BUTTONS;
/// Of the list of projects.
const LIST: f32 = 240.;
/// Of the buttons that open a machine.
const BUTTONS: f32 = 100. + 80. * ServerPage::ALL.len() as f32;

enum List<T> {
    Loading,
    Loaded(Vec<T>),
    Failed(SharedString),
    Unused,
}

impl<T> List<T> {
    fn items(&self) -> &[T] {
        if let Self::Loaded(items) = self { items } else { &[] }
    }

    /// Keeps what is there if it cannot be loaded again, and returns why.
    fn update(&mut self, result: anyhow::Result<Vec<T>>) -> Option<SharedString> {
        match result {
            Ok(items) => *self = Self::Loaded(items),
            Err(e) if e.is::<NotUsed>() => *self = Self::Unused,
            Err(e) => {
                let e = words::error(&e);
                if let Self::Loaded(items) = self
                    && !items.is_empty()
                {
                    return Some(e);
                }
                *self = Self::Failed(e);
            }
        }
        None
    }
}

pub struct CloudView {
    services: Arc<Services>,
    focus: FocusHandle,
    projects: List<Project>,
    recent: Vec<String>,
    /// The recent ones when the page was opened, so that rows do not move under the pointer.
    shown_recent: Vec<String>,
    project: Option<String>,
    /// By project, kept to be shown at once the next time.
    machines: HashMap<String, List<Machine>>,
    /// Addresses of saved servers.
    saved: Vec<String>,
    search: Entity<TextField>,
    error: Option<SharedString>,
    /// Why the projects that are shown could not be loaded again.
    stale: Option<SharedString>,
    /// Loading takes long enough to say so.
    slow: bool,
    /// Tells apart answers and timers of earlier loads.
    load: u64,
    refreshing: bool,
    scroll: ScrollHandle,
    /// Width of the page.
    room: f32,
    /// The window's buttons lie over the first panel.
    lead: bool,
}

impl EventEmitter<CloudEvent> for CloudView {}

impl Focusable for CloudView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl CloudView {
    pub fn new(services: Arc<Services>, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextField::new("Search projects", cx));
        cx.subscribe(&search, |this, _, _: &Submitted, cx| {
            // With a search the first match, unless another one was chosen with the arrows.
            let shown = this.shown_projects(cx).0;
            let chosen = shown.iter().any(|p| Some(&p.id) == this.project.as_ref());
            if let Some(project) = shown.first().filter(|_| !chosen) {
                this.choose(project.id.clone(), cx);
            }
        })
        .detach();
        cx.subscribe(&search, |_, _, _: &Changed, cx| cx.notify()).detach();
        let recent = std::fs::read(services.store.dir().join(RECENT_FILE)).ok();
        let recent = recent.and_then(|text| serde_json::from_slice(&text).ok());
        let recent: Vec<String> = recent.unwrap_or_default();
        Self {
            services,
            focus: cx.focus_handle(),
            projects: List::Loading,
            project: recent.first().cloned(),
            shown_recent: recent.clone(),
            recent,
            machines: HashMap::new(),
            saved: vec![],
            search,
            error: None,
            stale: None,
            slow: false,
            load: 0,
            refreshing: false,
            scroll: ScrollHandle::new(),
            room: 1000.,
            lead: false,
        }
    }

    /// Call when the page is shown. What was loaded before stays visible meanwhile.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.shown_recent = self.recent.clone();
        self.find_saved();
        self.load_projects(cx);
        self.load_machines(cx);
    }

    fn find_saved(&mut self) {
        let hosts = self.services.store.load().map_or(vec![], |data| data.visible_hosts());
        self.saved = hosts.into_iter().flat_map(|h| h.addresses).collect();
    }

    fn load_projects(&mut self, cx: &mut Context<Self>) {
        if let List::Failed(_) = self.projects {
            self.projects = List::Loading;
        }
        let gcloud = self.services.gcloud.clone();
        let work = runtime().spawn(async move { gcloud.projects().await });
        tasks::when_done(work, cx, |this, result, cx| {
            this.stale = this.projects.update(result);
            cx.notify();
        })
        .detach();
    }

    fn load_machines(&mut self, cx: &mut Context<Self>) {
        self.load += 1;
        (self.error, self.slow) = (None, false);
        let load = self.load;
        tasks::after(tasks::SLOW, cx, move |this, cx| {
            if this.load == load {
                this.slow = true;
                cx.notify();
            }
        })
        .detach();
        cx.notify();
        let Some(project) = self.project.clone() else { return };
        self.refreshing = true;
        let machines = self.machines.entry(project.clone()).or_insert(List::Loading);
        if let List::Failed(_) = machines {
            *machines = List::Loading;
        }
        let id = project.clone();
        let gcloud = self.services.gcloud.clone();
        let work = runtime().spawn(async move { gcloud.machines(&id).await });
        tasks::when_done(work, cx, move |this, result, cx| {
            let machines = this.machines.entry(project).or_insert(List::Loading);
            let error = machines.update(result);
            // Another project may have been chosen meanwhile.
            if this.load == load {
                this.error = error;
                this.refreshing = false;
            }
            cx.notify();
        })
        .detach();
    }

    fn choose(&mut self, project: String, cx: &mut Context<Self>) {
        if self.project.as_ref() == Some(&project) {
            return;
        }
        self.recent.retain(|p| *p != project);
        self.recent.insert(0, project.clone());
        self.recent.truncate(MAX_RECENT);
        // Only a convenience, so a failure to save it is not worth a message.
        if let Ok(text) = serde_json::to_vec(&self.recent) {
            let _ = std::fs::create_dir_all(self.services.store.dir());
            let _ = std::fs::write(self.services.store.dir().join(RECENT_FILE), text);
        }
        self.project = Some(project);
        self.load_machines(cx);
    }

    /// Matching projects, recent ones first, and how many of them are recent.
    fn shown_projects(&self, cx: &App) -> (Vec<Project>, usize) {
        let query = self.search.read(cx).text().trim().to_lowercase();
        let matches = |p: &&Project| {
            p.id.to_lowercase().contains(&query) || p.name.to_lowercase().contains(&query)
        };
        let all = || self.projects.items().iter().filter(matches);
        let recent = self.shown_recent.iter().filter_map(|id| all().find(|p| p.id == *id));
        let mut shown: Vec<Project> = recent.cloned().collect();
        let recent = shown.len();
        shown.extend(all().filter(|p| !self.shown_recent.contains(&p.id)).cloned());
        (shown, recent)
    }

    fn open(&mut self, machine: &Machine, what: Open, cx: &mut Context<Self>) {
        match self.services.store.load().and_then(|data| plan_for(&data, &machine.instance)) {
            Ok((name, plan)) => cx.emit(CloudEvent::Open { what, name, plan }),
            Err(e) => self.error = Some(words::error(&e)),
        }
        cx.notify();
    }

    fn save(&mut self, instance: &Instance, cx: &mut Context<Self>) {
        let host = Host {
            name: instance.name.clone(),
            group: Some(instance.project.clone()),
            addresses: vec![instance.to_string()],
            ..Host::default()
        };
        match self.services.store.save_host(host) {
            Ok(_) => cx.emit(CloudEvent::Added),
            Err(e) => self.error = Some(words::error(&e)),
        }
        self.find_saved();
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() || !self.search.focus_handle(cx).is_focused(window)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "up" | "down" => {
                let (shown, recent) = self.shown_projects(cx);
                let now = shown.iter().position(|p| Some(&p.id) == self.project.as_ref());
                let next = step(now, key == "up", shown.len());
                if let Some(project) = shown.get(next) {
                    self.choose(project.id.clone(), cx);
                    // After the headings.
                    let headings = if recent == 0 || next < recent { 1 } else { 2 };
                    self.scroll.scroll_to_item(next + headings);
                }
            }
            "escape" => {
                self.search.update(cx, |search, cx| search.set_text("", cx));
                self.focus.focus(window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn is_wide(&self) -> bool {
        self.room - LIST - GAP - 2. * MARGIN > WIDE
    }

    fn project(&self, i: usize, project: &Project, cx: &mut Context<Self>) -> AnyElement {
        let id = project.id.clone();
        let chosen = self.project.as_ref() == Some(&id);
        let color = if chosen { theme::accent() } else { theme::text_quiet() };
        let tip = (project.name != id).then(|| format!("{}, {id}", project.name));
        choice_row(("project", i), chosen)
            .h(px(30.))
            .text_color(if chosen { theme::text() } else { theme::text_soft() })
            .child(Icon::Cloud.draw(16., color))
            .child(div().flex_1().min_w_0().truncate().child(id.clone()))
            .when_some(tip, |d, tip| d.tooltip(tooltip(tip)))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(id.clone(), cx)))
            .into_any_element()
    }

    fn projects(&self, cx: &mut Context<Self>) -> Div {
        let (shown, recent) = self.shown_projects(cx);
        let heading = |text: &'static str| {
            list_heading(text).flex_none().px(px(10.)).pt(px(10.)).pb_1().into_any_element()
        };
        let mut rows: Vec<AnyElement> = Vec::new();
        for (i, project) in shown.iter().enumerate() {
            if i == 0 && recent > 0 {
                rows.push(heading("Recent"));
            } else if i == recent {
                rows.push(heading("All projects"));
            }
            rows.push(self.project(i, project, cx));
        }
        let note = match &self.projects {
            List::Loading => self.slow.then(|| quiet_text("Loading projects ...")),
            List::Failed(e) => Some(error_text(e.clone())),
            List::Loaded(all) if all.is_empty() => {
                Some(quiet_text("Your gcloud login has no projects."))
            }
            // Only said about a project.
            List::Unused => None,
            List::Loaded(_) if shown.is_empty() => Some(quiet_text("No such project.")),
            List::Loaded(_) => self.stale.clone().map(error_text),
        };
        side_panel(LIST, self.lead)
            .child(div().flex_none().child(self.search.clone()))
            .children(note.map(|note| note.px(px(10.)).pt(px(12.))))
            .child(
                div()
                    .id("projects")
                    .flex()
                    .flex_1()
                    .flex_col()
                    .min_h_0()
                    .gap(px(1.))
                    .pb(px(10.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows),
            )
    }

    fn machine(
        &self,
        i: usize,
        machine: &Machine,
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Machine { instance, status, .. } = machine;
        let (color, state) = match status.as_str() {
            "RUNNING" => (theme::success(), "Running".into()),
            "TERMINATED" => (theme::idle(), "Stopped".into()),
            other => (theme::attention(), capitalize(&other.to_lowercase())),
        };
        let act = |what: Open| {
            let machine = machine.clone();
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| this.open(&machine, what, cx))
        };
        let open = div().flex().flex_none().items_center().gap(px(2.)).w(px(BUTTONS)).px(px(4.));
        let open = if machine.is_running() {
            let pages = ServerPage::ALL.map(|page| {
                quiet((page.name(), i), page.icon(), page.name()).on_click(act(Open::Page(page)))
            });
            open.child(
                quiet(("terminal", i), Icon::Terminal, "Terminal").on_click(act(Open::Terminal)),
            )
            .children(pages)
        } else {
            open.child(quiet_text("Start it in Google Cloud first").px_2())
        };
        let to_save = instance.clone();
        let list = div().flex_none().w(px(124.)).px(px(4.));
        let list = if self.saved.contains(&instance.to_string()) {
            list.child(quiet_text("In your list").px_2())
        } else {
            list.child(
                quiet(("save", i), Icon::Plus, "Add to list")
                    .on_click(cx.listener(move |this, _, _, cx| this.save(&to_save, cx))),
            )
        };
        table_row(("machine", i), last, None)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(10.))
                    .min_w_0()
                    .px_3()
                    .child(tile(&instance.name, 26.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(instance.name.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(7.))
                    .w(px(108.))
                    .px_3()
                    .child(dot(color))
                    .child(div().min_w_0().truncate().child(state)),
            )
            .when(self.is_wide(), |d| {
                d.child(cell(0.18).text_color(theme::text_quiet()).child(instance.zone.clone()))
            })
            .child(open)
            .child(list)
            .into_any_element()
    }

    fn machines(&self, cx: &mut Context<Self>) -> Div {
        let page = panel().flex().flex_1().flex_col().min_w_0().h_full();
        let about = "Machines are reached through your gcloud login, so they need no public \
                     address. Nothing in Google Cloud is changed.";
        let Some(project) = self.project.clone() else {
            return page
                .child(page_header("Google Cloud", about, []))
                .child(empty_message("Choose a project on the left.", "").px(px(MARGIN)).pt_2());
        };
        let refresh = button("refresh", "Refresh")
            .icon(Icon::Sync)
            .enabled(!self.refreshing)
            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
            .into_any_element();
        let list = self.machines.get(&project).unwrap_or(&List::Loading);
        let note = match list {
            List::Loading => self.slow.then(|| quiet_text("Loading machines ...")),
            List::Unused => Some(quiet_text(NotUsed.to_string())),
            List::Failed(e) => Some(error_text(e.clone())),
            List::Loaded(all) => all.is_empty().then(|| quiet_text("No machines here.")),
        };
        let header = (!list.items().is_empty()).then(|| {
            let fixed =
                |width: f32, text: &'static str| div().flex_none().w(px(width)).px_3().child(text);
            let zone = self.is_wide().then(|| cell(0.18).child("Zone"));
            let start = [div().flex_1().min_w_0().px_3().child("Machine"), fixed(108., "State")];
            let end = [fixed(BUTTONS, "Open"), fixed(124., "Servers")];
            table_header(start.into_iter().chain(zone).chain(end))
        });
        let count = list.items().len();
        let rows: Vec<_> = list
            .items()
            .iter()
            .enumerate()
            .map(|(i, machine)| self.machine(i, machine, i + 1 == count, cx))
            .collect();
        page.child(page_header(project, about, [refresh])).child(
            page_body("machines")
                .children(self.error.clone().map(|e| error_text(e).pb_2()))
                .children(note)
                .children(header)
                .children(rows),
        )
    }
}

/// A machine saved as a host is opened as that host, which remembers its ports.
fn plan_for(data: &Data, instance: &Instance) -> anyhow::Result<(String, Plan)> {
    let address = instance.to_string();
    let saved = data.hosts.iter().find(|h| !h.deleted && h.addresses.contains(&address));
    Ok(match saved {
        Some(host) => (host.name.clone(), Plan::for_host(data, &host.id)?),
        None => (instance.name.clone(), Target::from(Address::Gcloud(instance.clone())).into()),
    })
}

impl Render for CloudView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .gap(px(GAP))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(self.projects(cx))
            .child(self.machines(cx))
    }
}

impl PageView for Entity<CloudView> {
    fn focus(&self, cx: &App) -> FocusHandle {
        self.focus_handle(cx)
    }

    fn draw(&self, room: Room, cx: &mut App) -> AnyElement {
        self.update(cx, |view, _| (view.room, view.lead) = (room.size.width.into(), room.lead));
        self.clone().into_any_element()
    }
}

impl ToolView for Entity<CloudView> {
    fn shown(&self, _: &mut Window, cx: &mut App) {
        self.update(cx, |view, cx| view.refresh(cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_list_that_cannot_be_loaded_again() {
        let failure = || Err(anyhow::anyhow!("no network"));
        let mut list = List::Loading;
        assert_eq!(list.update(failure()), None);
        assert!(matches!(&list, List::Failed(e) if e == "No network"));
        assert_eq!(list.update(Ok(vec![1])), None);
        assert_eq!(list.update(failure()).as_deref(), Some("No network"));
        assert_eq!(list.items(), [1]);
    }

    #[test]
    fn opens_saved_machines_as_hosts() {
        let instance = Instance::parse("iap://shop/europe-west3-a/web-1").unwrap();
        let mut data = Data::default();
        let (name, plan) = plan_for(&data, &instance).unwrap();
        assert_eq!((name.as_str(), &plan.host_id), ("web-1", &None));
        assert_eq!(plan.addresses[0].address, Address::Gcloud(instance.clone()));
        data.hosts.push(Host {
            id: "h".into(),
            name: "Shop".into(),
            addresses: vec![instance.to_string()],
            ..Host::default()
        });
        let (name, plan) = plan_for(&data, &instance).unwrap();
        assert_eq!((name.as_str(), plan.host_id.as_deref()), ("Shop", Some("h")));
    }
}
