//! Where each module is created and its events are connected to the window.

use std::path::PathBuf;
use std::rc::Rc;

use gpui::{Context, Entity, Window, prelude::*};

use crate::actions::Do;
use crate::core::ssh::Plan;
use crate::module::{ServerPage, ServerView, Tool, ToolView};
use crate::pages::cloud::{CloudEvent, CloudView, Open};
use crate::pages::files::{FilesEvent, FilesView};
use crate::pages::ports::{PortsView, PortsViewEvent};
use crate::pages::settings::SettingsPage;
use crate::pages::snippets::SnippetsPage;
use crate::pages::sync::SyncPage;
use crate::servers;
use crate::workspace::{Page, Workspace};

impl Workspace {
    pub(super) fn show_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        let shown = match &self.page {
            Page::Tool(shown, view) if *shown == tool => Some(view.clone()),
            _ => self.tools.get(&tool).cloned(),
        };
        let view = shown.unwrap_or_else(|| self.create_tool(tool, window, cx));
        if tool.is_kept() {
            self.tools.insert(tool, view.clone());
        }
        // Making it the page again would tell it that it was left.
        if !matches!(self.page, Page::Tool(shown, _) if shown == tool) {
            self.set_page(Page::Tool(tool, view.clone()), cx);
        }
        // Before it gets the focus, as this may change what in it takes the keys.
        view.shown(window, cx);
        self.activate(None, window, cx);
    }

    fn create_tool(
        &self,
        tool: Tool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Rc<dyn ToolView> {
        let services = self.services.clone();
        match tool {
            Tool::Cloud => Rc::new(self.create_cloud(window, cx)),
            Tool::Ports => {
                let view = cx.new(|cx| PortsView::new(self.ports.clone(), None, window, cx));
                cx.subscribe_in(&view, window, |this, _, event, window, cx| {
                    let PortsViewEvent::Open(host) = event;
                    let what = Do::Page(ServerPage::Ports, host.id.clone());
                    this.perform(&what, false, window, cx);
                })
                .detach();
                Rc::new(view)
            }
            Tool::Snippets => {
                Rc::new(cx.new(|cx| SnippetsPage::new(services.store.clone(), window, cx)))
            }
            Tool::Sync => {
                let page = cx.new(|cx| SyncPage::new(services, cx));
                cx.observe(&page, |this, _, cx| this.reload(cx)).detach();
                Rc::new(page)
            }
            Tool::Settings => Rc::new(cx.new(|cx| SettingsPage::new(window, cx))),
        }
    }

    fn create_cloud(&self, window: &mut Window, cx: &mut Context<Self>) -> Entity<CloudView> {
        let cloud = cx.new(|cx| CloudView::new(self.services.clone(), cx));
        cx.subscribe_in(&cloud, window, |this, _, event, window, cx| match event {
            CloudEvent::Added => this.reload(cx),
            CloudEvent::Open { what, name, plan } => {
                let (name, plan) = (name.clone(), plan.clone());
                match what {
                    Open::Terminal => this.open_terminal(name, plan, window, cx),
                    Open::Page(page) => this.open_page(*page, name, plan, window, cx),
                }
            }
        })
        .detach();
        cloud
    }

    pub(super) fn create_page(
        &mut self,
        page: ServerPage,
        name: &str,
        plan: &Plan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Rc<dyn ServerView> {
        match page {
            ServerPage::Files => self.create_files(name, plan, vec![], window, cx),
            ServerPage::Ports => {
                // They outlive their pages, so `Ports` has the connection and its events.
                self.ports.update(cx, |ports, cx| ports.show(name, plan, window, cx));
                let (ports, only) = (self.ports.clone(), Some(servers::key(plan)));
                listed(cx.new(|cx| PortsView::new(ports, only, window, cx)), cx)
            }
        }
    }

    pub(super) fn create_files(
        &mut self,
        name: &str,
        plan: &Plan,
        upload: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Rc<dyn ServerView> {
        let (name, plan, services) = (name.to_string(), plan.clone(), self.services.clone());
        let view = cx.new(|cx| FilesView::new(name, plan, services, upload, window, cx));
        cx.subscribe_in(&view, window, |this, view, event, window, cx| match event {
            FilesEvent::Save(save) => this.save_password(save, cx),
            FilesEvent::Close => this.close_page(view.entity_id(), window, cx),
        })
        .detach();
        listed(view, cx)
    }
}

/// The list of servers shows its state, so it is drawn again when that changes.
fn listed<V: 'static>(view: Entity<V>, cx: &mut Context<Workspace>) -> Rc<dyn ServerView>
where
    Entity<V>: ServerView,
{
    cx.observe(&view, |_, _, cx| cx.notify()).detach();
    Rc::new(view)
}
