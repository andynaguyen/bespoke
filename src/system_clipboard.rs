use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem};
use objc2_foundation::{NSArray, NSData, NSString};
use std::time::{Duration, Instant};

/// macOS waits 120 seconds for an app that doesn't deliver a type it promised, and does so for
/// every type. A read this long that brings nothing means the app is stuck.
const STUCK_AFTER: Duration = Duration::from_secs(5);

/// Password managers and others mark what they copy with these types (nspasteboard.org), often
/// without data, so that clipboard managers skip it.
const MARKER_PREFIX: &str = "org.nspasteboard.";

fn with_clipboard<R>(
    f: impl FnOnce(&mut arboard::Clipboard) -> Result<R, arboard::Error>,
) -> Result<R, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    f(&mut clipboard).map_err(|e| e.to_string())
}

#[derive(Clone, Copy)]
pub struct Clipboard;

impl Clipboard {
    pub fn write_text(&self, text: impl AsRef<str>) -> Result<(), String> {
        let text = text.as_ref().to_string();
        with_clipboard(move |c| c.set_text(text))
    }

    pub fn snapshot(&self) -> ClipboardSnapshot {
        snapshot(&NSPasteboard::generalPasteboard())
    }

    pub fn restore(&self, snapshot: &ClipboardSnapshot) {
        restore(&NSPasteboard::generalPasteboard(), snapshot);
    }

    /// Changes each time an app copies something.
    pub fn change_count(&self) -> isize {
        NSPasteboard::generalPasteboard().changeCount()
    }

    /// Restores unless something was copied since `change_count`.
    pub fn restore_if_unchanged(&self, snapshot: &ClipboardSnapshot, change_count: isize) {
        restore_if_unchanged(&NSPasteboard::generalPasteboard(), snapshot, change_count);
    }
}

/// Each type of a clipboard item and its data.
type SavedItem = Vec<(String, Vec<u8>)>;

/// Every item on the clipboard, or `None` when it held something that couldn't be read.
pub struct ClipboardSnapshot(Option<Vec<SavedItem>>);

fn snapshot(board: &NSPasteboard) -> ClipboardSnapshot {
    let Some(items) = board.pasteboardItems() else {
        return ClipboardSnapshot(None);
    };
    let mut stuck = false;
    let mut read_any = false;
    let mut saved = Vec::new();
    for item in &items {
        let mut types = Vec::new();
        for kind in &item.types() {
            let started = Instant::now();
            let data = if stuck { None } else { item.dataForType(&kind) };
            stuck |= data.is_none() && started.elapsed() > STUCK_AFTER;
            read_any |= data.is_some();
            let kind = kind.to_string();
            if let Some(data) = data {
                types.push((kind, data.to_vec()));
            } else if kind.starts_with(MARKER_PREFIX) {
                types.push((kind, Vec::new()));
            }
        }
        saved.push(types);
    }
    if stuck {
        log::warn!("The app that filled the clipboard is stuck, so some of it can't be restored");
    }
    ClipboardSnapshot((read_any || items.is_empty()).then_some(saved))
}

fn restore(board: &NSPasteboard, snapshot: &ClipboardSnapshot) {
    let Some(saved) = &snapshot.0 else {
        log::warn!("Couldn't read the previous clipboard, so there is nothing to restore");
        return;
    };
    let items: Vec<_> = saved
        .iter()
        .map(|types| {
            let item = NSPasteboardItem::new();
            for (kind, data) in types {
                item.setData_forType(&NSData::with_bytes(data), &NSString::from_str(kind));
            }
            ProtocolObject::from_retained(item)
        })
        .collect();
    board.clearContents();
    if !board.writeObjects(&NSArray::from_retained_slice(&items)) {
        log::warn!("Couldn't restore the previous clipboard");
    }
}

fn restore_if_unchanged(board: &NSPasteboard, snapshot: &ClipboardSnapshot, change_count: isize) {
    if board.changeCount() == change_count {
        restore(board, snapshot);
    } else {
        log::info!("Something was copied during the paste, leaving the clipboard untouched");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::msg_send;
    use objc2::rc::Retained;

    const TEXT: &str = "public.utf8-plain-text";
    const CONCEALED: &str = "org.nspasteboard.ConcealedType";

    struct PrivateBoard(Retained<NSPasteboard>);

    impl PrivateBoard {
        fn new(items: &[&[(&str, &str)]]) -> Self {
            let board = Self(NSPasteboard::pasteboardWithUniqueName());
            let items: Vec<_> = items
                .iter()
                .map(|types| {
                    let item = NSPasteboardItem::new();
                    for (kind, value) in *types {
                        let data = NSData::with_bytes(value.as_bytes());
                        assert!(item.setData_forType(&data, &NSString::from_str(kind)));
                    }
                    ProtocolObject::from_retained(item)
                })
                .collect();
            board.0.clearContents();
            assert!(board.0.writeObjects(&NSArray::from_retained_slice(&items)));
            board
        }

        fn declare(&self, types: &[&str]) {
            let types: Vec<_> = types.iter().map(|kind| NSString::from_str(kind)).collect();
            unsafe {
                self.0
                    .declareTypes_owner(&NSArray::from_retained_slice(&types), None)
            };
        }

        fn set(&self, kind: &str, value: &str) {
            let (value, kind) = (NSString::from_str(value), NSString::from_str(kind));
            assert!(self.0.setString_forType(&value, &kind));
        }

        fn contents(&self) -> Vec<Vec<(String, Option<String>)>> {
            let read = |item: Retained<NSPasteboardItem>| {
                let types = item.types();
                let value = |kind: &NSString| {
                    let data = item.dataForType(kind)?;
                    Some(String::from_utf8(data.to_vec()).unwrap())
                };
                types.iter().map(|k| (k.to_string(), value(&k))).collect()
            };
            self.0.pasteboardItems().unwrap().iter().map(read).collect()
        }

        fn dictate_over(&self) {
            let saved = snapshot(&self.0);
            self.declare(&[TEXT]);
            self.set(TEXT, "the dictation");
            restore_if_unchanged(&self.0, &saved, self.0.changeCount());
        }
    }

    impl Drop for PrivateBoard {
        fn drop(&mut self) {
            // SAFETY: only this test holds the pasteboard, and it is done with it.
            let _: () = unsafe { msg_send![&*self.0, releaseGlobally] };
        }
    }

    #[track_caller]
    fn assert_survives_a_dictation(items: &[&[(&str, &str)]]) {
        let board = PrivateBoard::new(items);
        let before = board.contents();
        assert_eq!(before.len(), items.len());
        board.dictate_over();
        assert_eq!(board.contents(), before);
    }

    #[test]
    fn a_copied_file_survives_a_dictation() {
        assert_survives_a_dictation(&[&[
            ("public.file-url", "file:///tmp/report.pdf"),
            (TEXT, "report.pdf"),
        ]]);
    }

    #[test]
    fn rich_text_survives_a_dictation() {
        assert_survives_a_dictation(&[&[("public.html", "<b>Hello</b>"), (TEXT, "Hello")]]);
    }

    #[test]
    fn a_custom_type_alone_survives_a_dictation() {
        assert_survives_a_dictation(&[&[("com.example.shape", "circle")]]);
    }

    #[test]
    fn several_items_survive_a_dictation() {
        assert_survives_a_dictation(&[
            &[("public.file-url", "file:///tmp/a.pdf"), (TEXT, "a.pdf")],
            &[("public.file-url", "file:///tmp/b.pdf"), (TEXT, "b.pdf")],
        ]);
    }

    #[test]
    fn an_empty_clipboard_is_empty_after_a_dictation() {
        assert_survives_a_dictation(&[]);
    }

    #[test]
    fn a_copied_password_stays_concealed_after_a_dictation() {
        let board = PrivateBoard::new(&[]);
        board.declare(&[TEXT, CONCEALED]);
        board.set(TEXT, "hunter2");
        board.dictate_over();
        assert_eq!(
            board.contents(),
            [[
                (TEXT.into(), Some("hunter2".into())),
                (CONCEALED.into(), Some(String::new()))
            ]]
        );
    }

    #[test]
    fn a_clipboard_that_cannot_be_read_is_not_cleared() {
        let board = PrivateBoard::new(&[]);
        board.declare(&["com.example.promised"]);
        board.dictate_over();
        assert_eq!(
            board.contents(),
            [[(TEXT.into(), Some("the dictation".into()))]]
        );
    }

    #[test]
    fn something_copied_during_the_paste_stays() {
        let board = PrivateBoard::new(&[&[(TEXT, "old")]]);
        let saved = snapshot(&board.0);
        board.declare(&[TEXT]);
        board.set(TEXT, "the dictation");
        let ours = board.0.changeCount();
        board.declare(&[TEXT]);
        board.set(TEXT, "new");
        restore_if_unchanged(&board.0, &saved, ours);
        assert_eq!(board.contents(), [[(TEXT.into(), Some("new".into()))]]);
    }
}
