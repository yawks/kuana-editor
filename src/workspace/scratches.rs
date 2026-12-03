//! Scratch files (`crate::scratch`): New Scratch File asks for a language
//! and opens an empty file; Scratch Files lists them, newest first, and ⌫
//! there moves one to the Trash (undoable, like the tree's deletes).

use std::time::SystemTime;

use super::*;
use crate::picker::{Choice, Picker, PickerEvent, PickerMode};

impl Workspace {
    pub(super) fn change_language_mode(&mut self, _: &ChangeLanguageMode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else { return };
        if !editor.read(cx).is_loaded() || editor.read(cx).doc.read(cx).large {
            return;
        }
        self.close_modal(window, cx);
        let doc = editor.read(cx).doc.clone();
        let current = doc.read(cx).language;
        let mut languages = Language::all();
        if let Some(at) = languages.iter().position(|l| *l == current) {
            let language = languages.remove(at);
            languages.insert(0, language);
        }
        let choices = languages
            .iter()
            .enumerate()
            .map(|(index, language)| {
                let suffix = match language {
                    Language::PlainText => Some("txt"),
                    Language::Extension(_) => language.extension().and_then(|d| d.file_suffix()),
                    _ => crate::languages::def(*language).and_then(|d| d.file_suffix()),
                };
                Choice {
                    id: index.to_string(),
                    file: suffix.map(|s| PathBuf::from(format!("scratch.{s}"))),
                    label: language.name().into(),
                    detail: suffix.map(|s| format!(".{s}").into()),
                    icon: None,
                }
            })
            .collect();
        let picker = cx.new(|cx| {
            let mut picker = Picker::new(PickerMode::Choices, None, Arc::new(Vec::new()), Vec::new(), Arc::new(Vec::new()), window, cx);
            picker.set_choices("Change Language Mode".into(), "Language", choices, cx);
            picker.set_title_icon(Icon::Braces, cx);
            picker
        });
        let subscription = cx.subscribe_in(&picker, window, move |ws, _, event: &PickerEvent, window, cx| match event {
            PickerEvent::Chosen(id) => {
                let language = id.parse::<usize>().ok().and_then(|index| languages.get(index)).copied();
                ws.close_modal(window, cx);
                let Some(language) = language else { return };
                let path = doc.read(cx).path.clone();
                if let Some(path) = &path {
                    ws.lsp.update(cx, |store, _| store.did_close(path));
                }
                doc.update(cx, |doc, cx| {
                    doc.choose_language(language);
                    cx.notify();
                });
                for view in ws.shown_editors(cx) {
                    if view.read(cx).doc == doc {
                        view.update(cx, |e, cx| e.language_changed(cx));
                    }
                }
                ws.lsp.update(cx, |store, cx| store.register(&editor, cx));
                cx.notify();
            }
            PickerEvent::Dismissed => ws.close_modal(window, cx),
            _ => {}
        });
        self.modals.open(Modal::Picker(picker), subscription);
        cx.notify();
    }

    pub(super) fn new_scratch_file(&mut self, _: &NewScratchFile, window: &mut Window, cx: &mut Context<Self>) {
        self.close_modal(window, cx);
        // The active file's language first: a scratch is often "this, but apart".
        let current = self.active_editor(cx).map(|e| e.read(cx).doc.read(cx).language.name());
        let mut languages = crate::scratch::languages();
        if let Some(at) = current.and_then(|name| languages.iter().position(|l| l.name == name)) {
            let language = languages.remove(at);
            languages.insert(0, language);
        }
        let choices = languages
            .into_iter()
            .map(|l| Choice {
                id: l.suffix.clone(),
                file: Some(PathBuf::from(format!("scratch.{}", l.suffix))),
                label: l.name.into(),
                detail: Some(format!(".{}", l.suffix).into()),
                icon: None,
            })
            .collect();
        let picker = cx.new(|cx| {
            let mut picker = Picker::new(PickerMode::Choices, None, Arc::new(Vec::new()), Vec::new(), Arc::new(Vec::new()), window, cx);
            picker.set_choices("New Scratch File".into(), "Language", choices, cx);
            picker.set_title_icon(Icon::FilePlus, cx);
            picker
        });
        let subscription = cx.subscribe_in(&picker, window, |ws, _, event: &PickerEvent, window, cx| match event {
            PickerEvent::Chosen(suffix) => {
                let suffix = suffix.clone();
                ws.close_modal(window, cx);
                match crate::scratch::create(&suffix) {
                    Ok(path) => ws.open_path(path, window, cx),
                    Err(e) => ws.toast(ToastKind::Error, "Couldn't create the scratch file", Some(e.to_string()), cx),
                }
            }
            PickerEvent::Dismissed => ws.close_modal(window, cx),
            _ => {}
        });
        self.modals.open(Modal::Picker(picker), subscription);
        cx.notify();
    }

    pub(super) fn show_scratches(&mut self, _: &ShowScratches, window: &mut Window, cx: &mut Context<Self>) {
        self.close_modal(window, cx);
        let choices = scratch_choices();
        let picker = cx.new(|cx| {
            let mut picker = Picker::new(PickerMode::Choices, None, Arc::new(Vec::new()), Vec::new(), Arc::new(Vec::new()), window, cx);
            picker.set_choices("Scratch Files".into(), "Filter scratch files", choices, cx);
            picker.set_title_icon(Icon::File, cx);
            picker.set_removable(cx);
            picker
        });
        let subscription = cx.subscribe_in(&picker, window, |ws, picker, event: &PickerEvent, window, cx| match event {
            PickerEvent::Chosen(path) => {
                let path = PathBuf::from(path);
                ws.close_modal(window, cx);
                ws.open_path(path, window, cx);
            }
            PickerEvent::RemoveChoice(path) => {
                let path = PathBuf::from(path);
                let dirty = ws.tab_for(&path, cx).is_some_and(|e| e.read(cx).doc.read(cx).is_dirty());
                if dirty {
                    // Unsaved edits would be lost: ask, as the tree does.
                    ws.close_modal(window, cx);
                    ws.confirm_trash(path, window, cx);
                } else {
                    let picker = picker.clone();
                    ws.move_to_trash_then(&path, window, cx, move |_, window, cx| {
                        let choices = scratch_choices();
                        picker.update(cx, |p, cx| p.refill_choices(choices, cx));
                        window.focus(&picker.focus_handle(cx));
                    });
                }
            }
            PickerEvent::Dismissed => ws.close_modal(window, cx),
            _ => {}
        });
        self.modals.open(Modal::Picker(picker), subscription);
        cx.notify();
    }
}

/// The scratch files as rows: name, when last changed, the file's icon.
fn scratch_choices() -> Vec<Choice> {
    let now = SystemTime::now();
    crate::scratch::list()
        .into_iter()
        .map(|(path, modified)| Choice {
            id: path.to_string_lossy().into_owned(),
            label: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
            detail: Some(ago(now, modified).into()),
            icon: None,
            file: Some(path),
        })
        .collect()
}

/// "just now", "5 min ago", "3 h ago", "2 days ago".
fn ago(now: SystemTime, then: SystemTime) -> String {
    let secs = now.duration_since(then).map_or(0, |d| d.as_secs());
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::harness::{self, settle};
    use gpui::TestAppContext;

    #[gpui::test]
    fn language_picker_changes_an_untitled_buffer_without_creating_a_file(cx: &mut TestAppContext) {
        harness::init(cx);
        let ws = harness::workspace(cx);
        ws.press(cx, NewFile);
        ws.type_text(cx, "const answer = 42;\n");
        let text = ws.active_text(cx);
        let dirty = ws.active_dirty(cx);
        ws.press(cx, ChangeLanguageMode);
        ws.update(cx, |ws, _, cx| {
            let Some(Modal::Picker(picker)) = &ws.modals.current else { panic!("language picker") };
            // Plain Text is first for this buffer; JavaScript follows it.
            picker.update(cx, |_, cx| cx.emit(PickerEvent::Chosen("1".into())));
        });
        settle(cx);
        assert!(ws.read(cx, |ws, _| ws.modals.current.is_none()));
        assert!(ws.active_path(cx).is_none());
        assert_eq!(ws.active_text(cx), text);
        assert_eq!(ws.active_dirty(cx), dirty);
        let editor = ws.active_editor(cx);
        editor.read_with(cx, |e, cx| {
            let doc = e.doc.read(cx);
            assert_eq!(doc.language, Language::JavaScript);
            assert!(doc.syntax().tree().is_some());
        });
    }

    #[gpui::test]
    fn language_picker_also_changes_an_existing_file_without_renaming_it(cx: &mut TestAppContext) {
        harness::init(cx);
        let project = harness::TempProject::new(&[("notes.txt", "const answer = 42;\n")]);
        let ws = harness::workspace(cx);
        ws.open(cx, &project.path("notes.txt"));
        ws.press(cx, ChangeLanguageMode);
        ws.update(cx, |ws, _, cx| {
            let Some(Modal::Picker(picker)) = &ws.modals.current else { panic!("language picker") };
            picker.update(cx, |_, cx| cx.emit(PickerEvent::Chosen("1".into())));
        });
        settle(cx);
        assert_eq!(ws.active_path(cx), Some(project.path("notes.txt")));
        assert!(!ws.active_dirty(cx));
        ws.active_editor(cx).read_with(cx, |e, cx| assert_eq!(e.doc.read(cx).language, Language::JavaScript));
        assert_eq!(project.read("notes.txt"), "const answer = 42;\n");
    }

    #[gpui::test]
    fn dismissing_the_language_picker_keeps_the_mode(cx: &mut TestAppContext) {
        harness::init(cx);
        let ws = harness::workspace(cx);
        ws.press(cx, NewFile);
        ws.press(cx, ChangeLanguageMode);
        ws.update(cx, |ws, _, cx| {
            let Some(Modal::Picker(picker)) = &ws.modals.current else { panic!("language picker") };
            picker.update(cx, |_, cx| cx.emit(PickerEvent::Dismissed));
        });
        settle(cx);
        assert!(ws.read(cx, |ws, _| ws.modals.current.is_none()));
        ws.active_editor(cx).read_with(cx, |e, cx| assert_eq!(e.doc.read(cx).language, Language::PlainText));
    }
}
