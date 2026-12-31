//! Dragging files of a server out of the window, into Finder for example. macOS asks for the
//! contents only after the drop, and says where to put them ("file promises").
//! GPUI itself can only drag files that are already on this computer, and only once the pointer
//! is outside the window's frame, even if another window lies over it.

use std::path::PathBuf;

use block2::RcBlock;
use gpui::{Context, DragMoveEvent, MouseButton, MouseUpEvent, PlatformInput, Window, point, px};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
};
use objc2_app_kit::{
    NSApplication, NSDragOperation, NSDraggingContext, NSDraggingItem, NSDraggingSession,
    NSDraggingSource, NSEvent, NSFilePromiseProvider, NSFilePromiseProviderDelegate,
    NSPasteboardWriting, NSWindow, NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSLocalizedDescriptionKey, NSPoint, NSRect, NSSize, NSString,
    NSURL,
};
use objc2_uniform_type_identifiers::{UTType, UTTypeData, UTTypeFolder};
use tokio::sync::mpsc;

use super::FilesView;
use super::drag::DraggedRows;
use super::jobs::{Verb, describe, name_of};
use crate::core::sftp::{Outcome, Side, Summary, Work};

/// A file to be written to `to`, asked for by the program it was dropped on.
struct Request {
    /// Position among the dragged files.
    index: usize,
    to: PathBuf,
    done: Done,
}

/// Tells the waiting program how it went; dropping it unused reports a failure.
pub struct Done(Option<RcBlock<dyn Fn(*mut NSError)>>);

// SAFETY: AppKit allows calling the completion handler from any thread, and it is called once.
unsafe impl Send for Done {}

impl Done {
    pub fn finish(mut self, error: Option<&str>) {
        self.report(error);
    }

    fn report(&mut self, error: Option<&str>) {
        let Some(handler) = self.0.take() else { return };
        let error = error.map(|text| {
            let text = NSString::from_str(text);
            let value: &AnyObject = &text;
            // SAFETY: a constant of the system.
            let info = NSDictionary::from_slices(&[unsafe { NSLocalizedDescriptionKey }], &[value]);
            let domain = NSString::from_str("Milliways");
            // SAFETY: the dictionary holds what the key above requires.
            unsafe { NSError::errorWithDomain_code_userInfo(&domain, 1, Some(&info)) }
        });
        handler.call((error
            .as_deref()
            .map_or(std::ptr::null_mut(), |e| std::ptr::from_ref(e).cast_mut()),));
    }
}

impl Drop for Done {
    fn drop(&mut self) {
        self.report(Some("The transfer was cancelled."));
    }
}

struct Promised {
    index: usize,
    name: String,
    requests: mpsc::UnboundedSender<Request>,
}

define_class!(
    // SAFETY: NSObject has no requirements for subclasses, and there is no Drop.
    #[unsafe(super(NSObject))]
    #[name = "MilliwaysPromise"]
    #[ivars = Promised]
    struct Promise;

    unsafe impl NSObjectProtocol for Promise {}

    unsafe impl NSFilePromiseProviderDelegate for Promise {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn name_for_type(&self, _: &NSFilePromiseProvider, _: &NSString) -> Retained<NSString> {
            NSString::from_str(&self.ivars().name)
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write(
            &self,
            _: &NSFilePromiseProvider,
            url: &NSURL,
            handler: &block2::DynBlock<dyn Fn(*mut NSError)>,
        ) {
            let done = Done(Some(handler.copy()));
            // Otherwise dropping `done` reports the failure.
            if let Some(to) = url.to_file_path() {
                let _ = self.ivars().requests.send(Request { index: self.ivars().index, to, done });
            }
        }
    }
);

define_class!(
    // SAFETY: as above.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MilliwaysDragSource"]
    struct Source;

    unsafe impl NSObjectProtocol for Source {}

    unsafe impl NSDraggingSource for Source {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn operations(&self, _: &NSDraggingSession, _: NSDraggingContext) -> NSDragOperation {
            NSDragOperation::Copy
        }
    }
);

/// Whether the pointer is over a window of another program that covers ours.
fn is_covered() -> bool {
    let Some(main) = MainThreadMarker::new() else { return false };
    let event = NSApplication::sharedApplication(main).currentEvent();
    let Some(own) = event.and_then(|event| event.window(main)) else { return false };
    let at = NSEvent::mouseLocation();
    let top = NSWindow::windowNumberAtPoint_belowWindowWithWindowNumber(at, 0, main);
    let NSRect { origin, size } = own.frame();
    let inside = (origin.x..origin.x + size.width).contains(&at.x)
        && (origin.y..origin.y + size.height).contains(&at.y);
    inside && top != 0 && top != own.windowNumber()
}

/// Hands a drag that is under way over to macOS. Takes paths and whether they are folders.
/// Unless they are `local`, requests come once they are dropped somewhere.
fn start(files: &[(PathBuf, bool)], local: bool) -> Option<mpsc::UnboundedReceiver<Request>> {
    let main = MainThreadMarker::new()?;
    let event = NSApplication::sharedApplication(main).currentEvent()?;
    let view = event.window(main)?.contentView()?;
    let at = view.convertPoint_fromView(event.locationInWindow(), None);
    let (requests, received) = mpsc::unbounded_channel();
    let mut items = Vec::new();
    for (index, (path, is_folder)) in files.iter().enumerate() {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let kind = if *is_folder {
            // SAFETY: a constant of the system.
            unsafe { UTTypeFolder }.retain()
        } else {
            let extension = name.rsplit_once('.').map(|(_, e)| NSString::from_str(e));
            let known = extension.and_then(|e| UTType::typeWithFilenameExtension(&e));
            // SAFETY: a constant of the system.
            known.unwrap_or_else(|| unsafe { UTTypeData }.retain())
        };
        let writer: Retained<ProtocolObject<dyn NSPasteboardWriting>> = if local {
            let Some(url) = NSURL::from_file_path(path) else { continue };
            ProtocolObject::from_retained(url)
        } else {
            let promised = Promised { index, name, requests: requests.clone() };
            let promise = Promise::alloc().set_ivars(promised);
            // SAFETY: the initializer of NSObject.
            let promise: Retained<Promise> = unsafe { msg_send![super(promise), init] };
            let kind_name = kind.identifier();
            let provider = NSFilePromiseProvider::initWithFileType_delegate(
                NSFilePromiseProvider::alloc(),
                &kind_name,
                ProtocolObject::from_ref(&*promise),
            );
            // The delegate is a weak reference, so something has to keep it alive.
            // SAFETY: any object is allowed here.
            unsafe { provider.setUserInfo(Some(&promise)) };
            ProtocolObject::from_retained(provider)
        };
        let item = NSDraggingItem::initWithPasteboardWriter(NSDraggingItem::alloc(), &writer);
        let icon = NSWorkspace::sharedWorkspace().iconForContentType(&kind);
        // Fanned out a little, up to a point.
        let shift = 4. * index.min(5) as f64;
        let place = NSPoint::new(at.x - 16. + shift, at.y - 16. - shift);
        let frame = NSRect::new(place, NSSize::new(32., 32.));
        // SAFETY: an image is a valid content.
        unsafe { item.setDraggingFrame_contents(frame, Some(&icon)) };
        items.push(item);
    }
    // AppKit aborts the program over an empty drag.
    if items.is_empty() {
        return None;
    }
    let source = Source::alloc(main).set_ivars(());
    // SAFETY: the initializer of NSObject.
    let source: Retained<Source> = unsafe { msg_send![super(source), init] };
    let items = NSArray::from_retained_slice(&items);
    view.beginDraggingSessionWithItems_event_source(
        &items,
        &event,
        ProtocolObject::from_ref(&*source),
    );
    Some(received)
}

impl FilesView {
    /// Notices a drag onto another program's window that lies over this one.
    pub(super) fn drag_covered(
        &mut self,
        event: &DragMoveEvent<DraggedRows>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = event.drag(cx).clone();
        if rows.view != cx.entity() || !is_covered() {
            return;
        }
        cx.defer_in(window, move |this, window, cx| {
            if cx.has_active_drag() {
                let files = rows.files.borrow().clone();
                this.hand_over(files, rows.side == Side::Local, window, cx);
            }
        });
    }

    /// Tells the program that waits for a download, if any, how it went.
    pub(super) fn keep_promise(&mut self, job: u64, summary: &Summary) {
        let Some(i) = self.promises.iter().position(|(id, _)| *id == job) else { return };
        let (_, done) = self.promises.remove(i);
        let is_complete = summary.outcome == Outcome::Completed
            && summary.errors.is_empty()
            && summary.skipped == 0;
        let (text, _) = describe(summary);
        let text = if text.is_empty() { "cancelled" } else { &text };
        done.finish((!is_complete).then_some(text));
    }

    pub(super) fn hand_over(
        &mut self,
        files: Vec<(PathBuf, bool)>,
        local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut requests) = start(&files, local) else { return };
        cx.stop_active_drag(window);
        cx.spawn_in(window, async move |this, cx| {
            // macOS keeps the release of the button to itself.
            let _ = cx.update(|window, cx| {
                let release = MouseUpEvent {
                    button: MouseButton::Left,
                    position: point(px(-1.), px(-1.)),
                    ..Default::default()
                };
                window.dispatch_event(PlatformInput::MouseUp(release), cx);
            });
            while let Some(Request { index, to, done }) = requests.recv().await {
                let (source, _) = files[index].clone();
                let started = this.update(cx, |this, cx| {
                    let what = name_of(&source);
                    let work = Work::Fetch { source, to };
                    let job = this.start(Verb::Download, what, Side::Local, work);
                    this.promises.push((job, done));
                    cx.notify();
                });
                if started.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}
