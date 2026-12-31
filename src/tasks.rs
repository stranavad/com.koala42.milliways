//! Work that runs beside the interface and comes back to a view.

use std::time::Duration;

use gpui::{Context, Task, Window};
use tokio::sync::mpsc;

/// Nothing says that it is loading before this.
pub const SLOW: Duration = Duration::from_millis(200);

/// Does something later, unless the task is dropped or the view is gone by then.
pub fn after<V: 'static>(
    delay: Duration,
    cx: &mut Context<V>,
    act: impl FnOnce(&mut V, &mut Context<V>) + 'static,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(delay).await;
        let _ = this.update(cx, act);
    })
}

/// Gives the result of work to the view, unless the work was given up or the view is gone.
pub fn when_done<V: 'static, R: 'static, E: 'static>(
    work: impl Future<Output = Result<R, E>> + 'static,
    cx: &mut Context<V>,
    act: impl FnOnce(&mut V, R, &mut Context<V>) + 'static,
) -> Task<()> {
    cx.spawn(async move |this, cx| {
        let Ok(result) = work.await else { return };
        let _ = this.update(cx, |this, cx| act(this, result, cx));
    })
}

/// Gives all events to the view and redraws it after each.
pub fn for_each<V: 'static, E: 'static>(
    mut events: mpsc::Receiver<E>,
    window: &mut Window,
    cx: &mut Context<V>,
    mut act: impl FnMut(&mut V, E, &mut Window, &mut Context<V>) + 'static,
) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        while let Some(event) = events.recv().await {
            let handled = this.update_in(cx, |this, window, cx| {
                act(this, event, window, cx);
                cx.notify();
            });
            if handled.is_err() {
                break;
            }
        }
    })
}
