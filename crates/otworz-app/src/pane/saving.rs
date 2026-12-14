//! Saving, and the questions that come up before text could be lost.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, EventEmitter, Keystroke, Role, div, prelude::*, px, rgb};
use otworz_editor::{Charset, SaveProgress};
use otworz_storage::save::{Conflict, Expected, SaveError};

use super::{Pane, State, file_name, format_bytes};
use crate::args::FileArg;
use crate::session::{SaveHow, SaveRequest, Saved};
use crate::settings::Settings;

/// What the user wanted to do when changes were not saved yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum After {
    Stay,
    CloseTab,
    CloseWindow,
    Quit,
}

/// For the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PaneEvent {
    /// The user has chosen another file to open.
    Open(PathBuf),
    /// Nothing can be lost in this tab any more, so go on.
    Proceed(After),
    /// The user wants to stay after all.
    Cancelled,
}

impl EventEmitter<PaneEvent> for Pane {}

pub struct Saving {
    pub progress: Arc<SaveProgress>,
    overwrite: bool,
}

impl Saving {
    pub fn is_overwrite(&self) -> bool {
        self.overwrite
    }
}

pub struct Question {
    pub text: String,
    /// The first one is the safest.
    pub answers: Vec<(&'static str, Answer)>,
    chosen: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Save,
    SaveAs,
    /// Do not save, and go on.
    Discard,
    /// Write into the existing file.
    Overwrite(PathBuf),
    /// Put a new file where the old one was deleted.
    Recreate(PathBuf),
    /// Copy recovered unsaved edits to the clipboard after a crash on a changed file (M5).
    CopyRecoveredEdits(String),
    /// Save although there seems to be too little free space.
    TryAnyway(PathBuf, Expected),
    Reload,
    Cancel,
}

impl Pane {
    /// Whether closing this tab would lose changes.
    pub fn has_changes(&self) -> bool {
        (self.modified && !self.discarded) || self.saving.is_some()
    }

    pub fn is_modified(&self) -> bool {
        self.modified
    }

    /// The user cancelled closing, so changes count again.
    pub fn keep_changes(&mut self) {
        self.discarded = false;
        self.after = After::Stay;
    }

    /// Asks what to do with the changes, then emits [`PaneEvent::Proceed`].
    pub fn ask_before(&mut self, after: After, cx: &mut Context<Self>) {
        self.after = after;
        if self.saving.is_none() {
            let text = format!("Save changes to {}?", self.name);
            let answers = vec![
                ("Save", Answer::Save),
                ("Don't save", Answer::Discard),
                ("Cancel", Answer::Cancel),
            ];
            self.ask_user(text, answers);
        }
        cx.notify();
    }

    fn ask_user(&mut self, text: String, answers: Vec<(&'static str, Answer)>) {
        self.question = Some(Question {
            text,
            answers,
            chosen: 0,
        });
    }

    pub(super) fn save(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Open { .. }) {
            return;
        }
        if self.untitled {
            return self.save_as(cx);
        }
        if self.saving.is_none() && self.stamp.is_some() && !self.modified && !self.outdated {
            return self.finish(cx);
        }
        let expected = match self.stamp.clone() {
            Some(opened) => Expected::File(opened),
            None => Expected::Nothing,
        };
        let how = SaveHow::Replace {
            expected,
            check_space: true,
        };
        self.start_save(self.file.path.clone(), how, cx);
    }

    pub(super) fn start_save(&mut self, path: PathBuf, how: SaveHow, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().filter(|_| self.saving.is_none()) else {
            return;
        };
        let progress = Arc::new(SaveProgress::default());
        let overwrite = matches!(how, SaveHow::Overwrite);
        session.save(SaveRequest {
            path,
            how,
            progress: progress.clone(),
        });
        self.saving = Some(Saving {
            progress,
            overwrite,
        });
        // Shows the progress of long saves.
        cx.spawn(async move |this, cx| {
            loop {
                let timer = cx.background_executor().timer(Duration::from_millis(200));
                timer.await;
                let saving = this.update(cx, |this, cx| {
                    cx.notify();
                    this.saving.is_some()
                });
                if !saving.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn save_as(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Open { .. }) || self.saving.is_some() {
            return;
        }
        let directory = match self.file.path.parent() {
            Some(folder) if folder.is_absolute() => folder.to_owned(),
            // A new document: where the user keeps files.
            _ => home(),
        };
        let chosen = cx.prompt_for_new_path(&directory, Some(&self.name));
        cx.spawn(async move |this, cx| {
            let chosen = chosen.await;
            // Fails only if the tab is closed.
            let _ = this.update(cx, |this, cx| {
                match chosen {
                    Ok(Ok(Some(path))) => {
                        let how = SaveHow::Replace {
                            expected: Expected::Anything,
                            check_space: true,
                        };
                        this.start_save(path, how, cx);
                    }
                    Ok(Err(e)) => this.note = Some(format!("cannot ask for a file name: {e}")),
                    _ => this.stay(cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Escape while saving.
    pub(super) fn cancel_saving(&mut self) -> bool {
        let saving = self.saving.as_ref().filter(|s| !s.overwrite);
        if let Some(saving) = saving {
            saving.progress.cancel();
        }
        saving.is_some()
    }

    pub(super) fn receive_saved(&mut self, saved: Saved, cx: &mut Context<Self>) {
        let Saved {
            path,
            how,
            result,
            reopen,
        } = saved;
        self.saving = None;
        let name = file_name(&path);
        match result {
            Ok(stamp) => {
                self.saved_in(&path, cx);
                self.name = name;
                self.file = FileArg::exact(path);
                self.stamp = Some(stamp);
                self.modified = false;
                self.outdated = false;
                self.external_change = None;
                self.note = Some("saved".to_owned());
                // A screen that is on its way may still say that there are changes.
                self.navigate(|n| n.refresh());
                if reopen && self.after == After::Stay {
                    // The user has seen and saved the text like this.
                    self.charset_is_chosen |= self.charset != Charset::default();
                    self.reload(cx);
                }
                self.finish(cx);
            }
            Err(SaveError::Conflict(conflict)) => self.ask_about(conflict, path, how, &name),
            Err(SaveError::NotDurable(stamp, e)) => {
                // Still counts as edited, so that saving again tries again.
                self.saved_in(&path, cx);
                self.name = name;
                self.file = FileArg::exact(path);
                self.stamp = Some(stamp);
                self.note = Some(format!("written, but the disk did not confirm it: {e}"));
                self.stay(cx);
            }
            Err(SaveError::Io(e)) => {
                self.note = Some(if matches!(how, SaveHow::Overwrite) {
                    format!("saving failed, and {name} may be damaged: {e}")
                } else {
                    format!("not saved, {name} is unchanged: {e}")
                });
                self.stay(cx);
            }
        }
    }

    /// The document is in this file now, which may be another one than before.
    fn saved_in(&mut self, path: &Path, cx: &mut Context<Self>) {
        if path == self.file.path {
            return;
        }
        crate::recent::add(path, cx);
        if std::mem::take(&mut self.untitled)
            && let Some(session) = &self.session
        {
            // Its name may tell what language it is in.
            session.named(path.to_owned());
        }
    }

    fn ask_about(&mut self, conflict: Conflict, path: PathBuf, how: SaveHow, name: &str) {
        const RISK: &str = "Overwriting writes into the existing file without a backup: \
                            a crash or a full disk meanwhile damages it.";
        let mut answers = vec![("Save as…", Answer::SaveAs)];
        let text = match conflict {
            Conflict::Changed => {
                answers.push(("Overwrite", Answer::Overwrite(path)));
                answers.push(("Reload, lose my changes", Answer::Reload));
                format!(
                    "Another program changed {name}. Text that was not on the screen yet may \
                     already include its changes. {RISK}"
                )
            }
            Conflict::HardLinks => {
                answers.push(("Overwrite", Answer::Overwrite(path)));
                format!("{name} also has other names (hard links). {RISK}")
            }
            Conflict::NoSpace {
                needed,
                available,
                exists,
            } => {
                let expected = match how {
                    SaveHow::Replace { expected, .. } => expected,
                    SaveHow::Overwrite => Expected::Anything,
                };
                answers.push(("Try anyway", Answer::TryAnyway(path.clone(), expected)));
                let mut text = format!(
                    "Saving {name} needs {} of free space for a new copy, and there seems to \
                     be only {}. Trying is safe: if the disk gets full, the file stays as it is.",
                    format_bytes(needed),
                    format_bytes(available)
                );
                if exists {
                    answers.push(("Overwrite", Answer::Overwrite(path)));
                    text = format!("{text} {RISK}");
                }
                text
            }
            Conflict::Deleted => {
                answers.push(("Save it again", Answer::Recreate(path)));
                format!("{name} was deleted or moved.")
            }
        };
        answers.push(("Cancel", Answer::Cancel));
        self.ask_user(text, answers);
    }

    /// Cmd+R.
    pub(super) fn ask_to_reload(&mut self, cx: &mut Context<Self>) {
        // A new document is in no file that it could be read from.
        if self.saving.is_some() || self.untitled {
            return;
        }
        if !self.modified {
            return self.reload(cx);
        }
        let text = format!("Reload {} and lose your changes?", self.name);
        let answers = vec![("Cancel", Answer::Cancel), ("Reload", Answer::Reload)];
        self.ask_user(text, answers);
    }

    pub(super) fn answer(&mut self, answer: Answer, cx: &mut Context<Self>) {
        self.question = None;
        match answer {
            Answer::Save => self.save(cx),
            Answer::SaveAs => self.save_as(cx),
            Answer::Discard => {
                self.discarded = true;
                self.finish(cx);
            }
            Answer::Overwrite(path) => self.start_save(path, SaveHow::Overwrite, cx),
            Answer::Recreate(path) => {
                let how = SaveHow::Replace {
                    expected: Expected::Nothing,
                    check_space: true,
                };
                self.start_save(path, how, cx);
            }
            Answer::TryAnyway(path, expected) => {
                let how = SaveHow::Replace {
                    expected,
                    check_space: false,
                };
                self.start_save(path, how, cx);
            }
            Answer::CopyRecoveredEdits(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.note = Some("copied recovered edits to clipboard".to_owned());
                self.stay(cx);
            }
            Answer::Reload => {
                self.reload(cx);
                self.stay(cx);
            }
            Answer::Cancel => self.stay(cx),
        }
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        let after = std::mem::replace(&mut self.after, After::Stay);
        if after != After::Stay {
            cx.emit(PaneEvent::Proceed(after));
        }
    }

    fn stay(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.after, After::Stay) != After::Stay {
            cx.emit(PaneEvent::Cancelled);
        }
    }

    /// All keys belong to the question while there is one.
    pub(super) fn question_key(&mut self, key: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(question) = &mut self.question else {
            return false;
        };
        let count = question.answers.len();
        match key.key.as_str() {
            "escape" => self.answer(Answer::Cancel, cx),
            "enter" => {
                let (_, answer) = question.answers[question.chosen].clone();
                self.answer(answer, cx);
            }
            "tab" if key.modifiers.shift => question.chosen = (question.chosen + count - 1) % count,
            "left" => question.chosen = (question.chosen + count - 1) % count,
            "tab" | "right" => question.chosen = (question.chosen + 1) % count,
            _ => {}
        }
        true
    }

    /// What the status bar says about saving.
    pub(super) fn saving_status(&self, size: u64) -> Option<String> {
        let saving = self.saving.as_ref()?;
        let done = format_bytes(saving.progress.written());
        let cancel = if saving.overwrite {
            ""
        } else {
            " (Esc to cancel)"
        };
        Some(format!("saving, {done} of {}{cancel}", format_bytes(size)))
    }

    /// Offers to copy recovered edits when the file changed on disk after a crash (M5).
    pub(super) fn ask_recovered_edits(&mut self, journal: &Path, edited: String) {
        self.question = Some(Question {
            text: format!(
                "The file changed after Otworz stopped unexpectedly. Your unsaved edits are kept in {}.",
                journal.display()
            ),
            answers: vec![
                ("Keep journal", Answer::Cancel),
                ("Copy recovered edits", Answer::CopyRecoveredEdits(edited)),
            ],
            chosen: 0,
        });
    }

    /// Covers the lower part of the text, so that the rows do not move.
    pub(super) fn render_question(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let question = self.question.as_ref()?;
        let theme = Settings::get(cx).theme(cx);
        let buttons = question
            .answers
            .iter()
            .enumerate()
            .map(|(i, (label, answer))| {
                let answer = answer.clone();
                div()
                    .id(("answer", i))
                    .role(Role::Button)
                    .aria_label(*label)
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(if i == question.chosen {
                        theme.chosen_button
                    } else {
                        theme.button
                    }))
                    .child(*label)
                    .on_click(cx.listener(move |this, _, _, cx| this.answer(answer.clone(), cx)))
            });
        Some(
            div()
                .id("question")
                .role(Role::AlertDialog)
                .aria_label(question.text.clone())
                .absolute()
                .bottom_0()
                .left_0()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .bg(rgb(theme.question))
                .border_t(px(1.))
                .border_color(rgb(theme.button))
                .occlude()
                .child(div().child(question.text.clone()))
                .child(div().flex().flex_wrap().gap_2().children(buttons)),
        )
    }
}

/// Where the user keeps files. Reads only the environment.
pub fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_default()
}
