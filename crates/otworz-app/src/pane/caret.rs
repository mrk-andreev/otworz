//! How the caret moves, pulses and blinks, and how typed characters appear (FR-UI-7).
//!
//! Only the painting lags behind: the text and the caret of the document are always
//! where they should be, so nothing here delays typing.

use std::ops::Range;
use std::time::{Duration, Instant};

use gpui::{Context, Task, Window};

use super::{Pane, ShownRow};

/// One move, however far. As in JetBrains' editors, see `docs/competitive-analysis.md`.
const GLIDE: Duration = Duration::from_millis(120);
/// A move while typing, so that the caret never lags behind the text.
const QUICK: Duration = Duration::from_millis(60);
/// One pulse of the caret after an edit: it grows for a moment. As in Fleet, it goes on
/// while the answer is awaited, and while keys follow each other.
const BEAT: Duration = Duration::from_millis(300);
/// A typed character until it has its full colour.
const APPEAR: Duration = Duration::from_millis(110);
/// Typed characters can be read at once.
const FIRST_OPACITY: f32 = 0.45;
/// More are shown without an animation.
const MAX_FRESH: usize = 64;

/// The caret stays visible this long after the last key or move.
const HOLD: Duration = Duration::from_millis(500);
const BLINK: Duration = Duration::from_millis(1000);
/// From the start of fading out until it starts to fade in.
const DARK: Duration = Duration::from_millis(500);
const FADE: Duration = Duration::from_millis(150);
/// Blinking goes on for as long as the window is active, so it does not use every frame.
const FADE_STEP: Duration = Duration::from_millis(30);

#[derive(Default)]
pub struct Caret {
    /// `None` if the caret is not on the screen.
    glide: Option<Glide>,
    /// Not painted yet since the last key.
    stirred: bool,
    /// The last key or move.
    active: Option<Instant>,
    /// The last action typed characters.
    typing: bool,
    /// Typed characters that do not have their full colour yet. At most [`MAX_FRESH`].
    fresh: Vec<Fresh>,
    /// After an edit.
    pulse: Option<Pulse>,
    /// An edit was asked for and not painted yet.
    edited: bool,
    /// Wakes the pane when blinking changes something.
    blinking: Option<Task<()>>,
    /// In the last frame.
    #[cfg(test)]
    pub painted: Option<Painted>,
}

/// From the start of the text, in pixels, and from the first row of the screen, in rows.
/// The text can scroll sideways meanwhile.
type Place = (f32, f32);

/// What is painted: the place of the caret, how far it has grown from 0 to 1, and its
/// opacity.
pub type Painted = (Place, f32, f32);

struct Glide {
    from: Place,
    to: Place,
    since: Instant,
    /// Typed, so as quick as can still be seen.
    quick: bool,
}

struct Pulse {
    since: Instant,
    /// A beat that starts until then is played in full.
    until: Instant,
}

struct Fresh {
    /// Offset of the row.
    row: u64,
    range: Range<usize>,
    /// `None` until it is painted.
    since: Option<Instant>,
}

impl Glide {
    fn at(&self, now: Instant) -> Place {
        let passed = now - self.since;
        let done = if self.quick {
            1. - (1. - progress(passed, QUICK)).powi(3)
        } else {
            // Starts gently and is soon near the target.
            let done = progress(passed, GLIDE);
            1. - (1. - done).powi(3) * (1. + 2. * done)
        };
        (
            between(self.from.0, self.to.0, done),
            between(self.from.1, self.to.1, done),
        )
    }

    fn is_moving(&self, now: Instant) -> bool {
        self.from != self.to && now - self.since < GLIDE
    }
}

impl Pulse {
    /// From 0 to 1, or `None` when it is over.
    fn size(&self, now: Instant) -> Option<f32> {
        let passed = now.checked_duration_since(self.since)?.as_secs_f32();
        let beat = BEAT.as_secs_f32();
        let beats = (passed / beat).floor();
        let start = self.since + Duration::from_secs_f32(beats * beat);
        if start > self.until {
            return None;
        }
        // Grown soon, and then slowly back.
        let at = passed / beat - beats;
        Some((std::f32::consts::PI * at.sqrt()).sin())
    }
}

/// Exactly `to` at the end.
fn between(from: f32, to: f32, done: f32) -> f32 {
    if done < 1. {
        from + (to - from) * done
    } else {
        to
    }
}

impl Caret {
    /// The user pressed a key or clicked.
    pub fn act(&mut self, types: bool, edits: bool) {
        self.stirred = true;
        self.typing = types;
        self.edited |= edits;
    }

    /// New rows are on the screen. What is painted stays with its row.
    pub fn follow_rows(&mut self, old: &[ShownRow], new: &[ShownRow]) {
        let find = |offset| new.binary_search_by_key(&offset, |r| r.offset).ok();
        if let Some(glide) = &mut self.glide {
            let caret = old.iter().position(|r| r.caret.is_some()).unwrap_or(0);
            // Rows above the caret keep their offsets if the edit was at the caret.
            let mut above = old.iter().enumerate().take(caret + 1).rev();
            let moved = above.find_map(|(was, r)| Some(find(r.offset)? as f32 - was as f32));
            match moved {
                Some(rows) => {
                    glide.from.1 += rows;
                    glide.to.1 += rows;
                }
                // Another part of the file. There is no way from there to here.
                None => self.glide = None,
            }
        }
        self.fresh.retain(|fresh| {
            let was = old.iter().find(|r| r.offset == fresh.row);
            let is = find(fresh.row).map(|i| &new[i]);
            let text = |r: &ShownRow| r.text.get(fresh.range.clone()).map(str::to_owned);
            matches!((was.and_then(text), is.and_then(text)), (Some(a), Some(b)) if a == b)
        });
        if self.typing
            && self.fresh.len() < MAX_FRESH
            && let Some((row, range)) = typed(old, new)
        {
            self.fresh.push(Fresh {
                row,
                range,
                since: None,
            });
        }
    }

    /// Where the caret is now, if it is on the screen. `still` is for users who do not
    /// want animations.
    fn aim(&mut self, to: Option<Place>, now: Instant, still: bool) -> Option<Place> {
        if std::mem::take(&mut self.stirred) {
            self.active = Some(now);
        }
        let Some(to) = to else {
            self.glide = None;
            return None;
        };
        if self.glide.as_ref().is_none_or(|glide| glide.to != to) {
            let from = self.glide.as_ref().map(|glide| glide.at(now));
            self.active = Some(now);
            self.glide = Some(Glide {
                from: from.unwrap_or(to),
                to,
                since: now,
                quick: self.typing,
            });
        }
        let glide = self.glide.as_ref()?;
        Some(if still { to } else { glide.at(now) })
    }

    /// How far the caret has grown. `waiting` for the answer to an edit.
    fn pulse(&mut self, now: Instant, waiting: bool, still: bool) -> f32 {
        let edited = std::mem::take(&mut self.edited);
        if still {
            self.pulse = None;
            return 0.;
        }
        match &mut self.pulse {
            Some(pulse) if edited || waiting => pulse.until = now,
            Some(_) => {}
            None if edited => {
                self.pulse = Some(Pulse {
                    since: now,
                    until: now,
                })
            }
            None => {}
        }
        let grown = self.pulse.as_ref().and_then(|pulse| pulse.size(now));
        if grown.is_none() {
            self.pulse = None;
        } else {
            self.active = Some(now); // no blinking meanwhile
        }
        grown.unwrap_or(0.)
    }

    /// Characters in a row that are still appearing, with their opacity.
    pub fn appearing(&self, row: &ShownRow, now: Instant) -> Vec<(Range<usize>, f32)> {
        let fresh = self.fresh.iter().filter(|fresh| fresh.row == row.offset);
        fresh
            .map(|fresh| {
                let left = 1. - progress(now - fresh.since.unwrap_or(now), APPEAR);
                let opacity = 1. - (1. - FIRST_OPACITY) * left * left;
                (fresh.range.clone(), opacity)
            })
            .collect()
    }

    /// Drops what is done, and starts what was not painted yet.
    fn appear(&mut self, now: Instant, still: bool) {
        for fresh in &mut self.fresh {
            fresh.since.get_or_insert(now);
        }
        self.fresh
            .retain(|fresh| !still && fresh.since.is_some_and(|since| now - since < APPEAR));
    }

    fn is_animated(&self, now: Instant) -> bool {
        let glides = self
            .glide
            .as_ref()
            .is_some_and(|glide| glide.is_moving(now));
        glides || !self.fresh.is_empty() || self.pulse.is_some()
    }

    /// Opacity of a blinking caret, and when that changes.
    fn blink(&self, now: Instant, still: bool) -> (f32, Duration) {
        let idle = self.active.map_or(Duration::ZERO, |active| now - active);
        let Some(blinking) = idle.checked_sub(HOLD) else {
            return (1., HOLD - idle);
        };
        let at = Duration::from_millis((blinking.as_millis() % BLINK.as_millis()) as u64);
        let fade = if still { Duration::ZERO } else { FADE };
        if at < fade {
            (1. - progress(at, fade), FADE_STEP)
        } else if at < DARK {
            (0., DARK - at)
        } else if at < DARK + fade {
            (progress(at - DARK, fade), FADE_STEP)
        } else {
            (1., BLINK - at)
        }
    }

    #[cfg(test)]
    pub fn is_fading(&self) -> bool {
        !self.fresh.is_empty()
    }

    pub fn hide(&mut self) {
        self.glide = None;
        self.fresh.clear();
        self.pulse = None;
        self.blinking = None;
    }
}

impl Pane {
    /// Place and opacity of the caret in this frame. Asks for more frames only while
    /// something moves.
    pub(super) fn animate_caret(
        &mut self,
        to: Option<Place>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Painted> {
        let painted = self.next_caret(to, window, cx);
        #[cfg(test)]
        {
            self.caret.painted = painted;
        }
        painted
    }

    fn next_caret(
        &mut self,
        to: Option<Place>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Painted> {
        let now = cx.background_executor().now();
        let still = cx.reduce_motion();
        let place = self.caret.aim(to, now, still);
        let waiting =
            matches!(&self.state, super::State::Open { navigator, .. } if navigator.is_waiting());
        let grown = self.caret.pulse(now, waiting, still);
        self.caret.appear(now, still);
        if !still && self.caret.is_animated(now) {
            window.request_animation_frame();
        }
        let blinks = place.is_some() && window.is_window_active() && self.focus.is_focused(window);
        if !blinks {
            self.caret.blinking = None;
            return Some((place?, grown, 1.));
        }
        if self.caret.blinking.is_none() {
            self.caret.active = Some(now); // visible first
            self.caret.blinking = Some(cx.spawn(async move |this, cx| {
                loop {
                    let wait = this.update(cx, |this, cx| {
                        let now = cx.background_executor().now();
                        this.caret.blink(now, cx.reduce_motion()).1
                    });
                    let Ok(wait) = wait else { break }; // the tab is closed
                    cx.background_executor().timer(wait).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }));
        }
        Some((place?, grown, self.caret.blink(now, still).0))
    }
}

/// The characters that were typed between two screens.
fn typed(old: &[ShownRow], new: &[ShownRow]) -> Option<(u64, Range<usize>)> {
    let with_caret = |r: &&ShownRow| r.caret.is_some();
    let (old, new) = (old.iter().find(with_caret)?, new.iter().find(with_caret)?);
    // What is typed replaces the selection.
    let start = if old.selected.is_empty() {
        old.caret?
    } else {
        old.selected.start
    };
    let end = new.caret?;
    let same = old.offset == new.offset
        && start < end
        && old.text.get(..start)? == new.text.get(..start)?;
    same.then_some((new.offset, start..end))
}

/// From 0 to 1.
fn progress(passed: Duration, whole: Duration) -> f32 {
    (passed.as_secs_f32() / whole.as_secs_f32()).min(1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(start: Instant, milliseconds: u64) -> Instant {
        start + Duration::from_millis(milliseconds)
    }

    // covers: FR-UI-7
    #[test]
    fn the_caret_pulses_while_the_answer_to_an_edit_is_awaited() {
        let start = Instant::now(); // only a base for the times below
        let mut caret = Caret::default();
        caret.act(true, true);
        assert_eq!(caret.pulse(start, true, false), 0.);
        assert!(caret.pulse(at(start, 75), true, false) > 0.9);
        // Still waiting: one more beat starts, and the one after it.
        assert!(caret.pulse(at(start, 380), true, false) > 0.5);
        assert!(caret.pulse(at(start, 620), true, false) > 0.5);
        // The answer came during the third beat, which ends normally.
        assert!(caret.pulse(at(start, 850), false, false) > 0.);
        assert_eq!(caret.pulse(at(start, 905), false, false), 0.);
        assert!(caret.pulse.is_none());

        // Nothing starts without an edit.
        assert_eq!(caret.pulse(at(start, 1000), true, false), 0.);
        caret.act(false, false);
        assert_eq!(caret.pulse(at(start, 1100), false, false), 0.);
        caret.act(true, true);
        assert_eq!(caret.pulse(at(start, 1200), false, true), 0.);
    }
}
