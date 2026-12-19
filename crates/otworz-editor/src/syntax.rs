//! Where to start lexing so that the rows on screen get the right colours, also after
//! edits (docs/architecture.md §6.5).
//!
//! The background scan stores the lexer's state at checkpoints of the *original* file. An
//! edit can change the meaning of everything after it, for example by opening a quote.
//! So each edit is *suspect* until lexing from it arrives at a checkpoint in the state
//! that is stored there. Checkpoints after a suspect edit are not used.
//!
//! Lexing has a time budget (NFR-SEC-2, ADR-0032). A lexer that takes longer than it for
//! a screen, or for a block of the scan, is not run again for the file.

use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use otworz_storage::{FileHandle, IoCtx};
use otworz_syntax::{Language, State, Token};
use otworz_text::document::Document;
use otworz_text::line_index::{LineIndex, LineScan};

/// Bytes after the rows on screen that can decide about the last token in them.
pub const LOOKAHEAD: u64 = 256;
/// How far back to look for the start of a line.
const LINE_REACH: u64 = 64 << 10;
/// Distance between the states that are kept around the screen.
const STRIDE: u64 = 64 << 10;
const MAX_RECENT: usize = 64;
const MAX_SUSPECTS: usize = 1000;
/// Suspects that are looked at for one screen.
const MAX_CHECKS: usize = 4;

/// Tells how long lexing took. A trait only so that tests can make a lexer look slow.
pub trait Clock: fmt::Debug + Send + Sync {
    /// The time since some fixed moment. It never goes back.
    fn now(&self) -> Duration;
}

/// The monotonic clock of the system.
#[derive(Debug)]
pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// How long lexing may take before colours are turned off for the file (NFR-SEC-2,
/// ADR-0032): `at_least`, plus `per_byte` for each byte lexed, for each screen and for
/// each block of the scan. Only the lexer is timed, on bytes already read, so a slow
/// disk is not blamed on it.
#[derive(Clone, Debug)]
pub struct LexerBudget {
    pub clock: Arc<dyn Clock>,
    /// Whatever the amount: the system can put a thread aside for a while, and a short
    /// screen should not lose its colours for that.
    pub at_least: Duration,
    pub per_byte: Duration,
}

impl Default for LexerBudget {
    /// The slowest lexer runs at about 3 ns a byte in a release build and 35 ns in a
    /// debug build, so a linear one stays far below these on any input.
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemClock::default()),
            at_least: Duration::from_millis(500),
            per_byte: Duration::from_nanos(250),
        }
    }
}

impl LexerBudget {
    fn allows(&self, meter: Meter) -> bool {
        let per_byte = self
            .per_byte
            .as_nanos()
            .saturating_mul(u128::from(meter.bytes));
        meter.spent.as_nanos() <= self.at_least.as_nanos().saturating_add(per_byte)
    }
}

/// Lexing done since it was reset.
#[derive(Clone, Copy, Debug, Default)]
struct Meter {
    spent: Duration,
    bytes: u64,
}

impl Meter {
    /// Runs `lex` on `bytes` and counts the time it takes.
    fn time<T>(&mut self, clock: &dyn Clock, bytes: usize, lex: impl FnOnce() -> T) -> T {
        let start = clock.now();
        let result = lex();
        let spent = clock.now().saturating_sub(start);
        self.spent = self.spent.saturating_add(spent);
        self.bytes = self.bytes.saturating_add(bytes as u64);
        result
    }
}

/// The state at every checkpoint of the line index: at most 8 bytes each, so 8 MiB.
#[derive(Debug)]
struct Checkpoints {
    /// `states[k]` is the state at `k * interval` of the original file.
    states: Vec<State>,
    /// The state at the end of the scanned part.
    end: State,
    /// Lexing took longer than its budget, in the scan or for a screen. Shared, so that
    /// the scan and the screens both stop.
    too_slow: bool,
}

/// What a [`FileView`](crate::FileView) needs to find tokens.
#[derive(Debug)]
pub struct Syntax {
    language: Language,
    interval: u64,
    checkpoints: Arc<Mutex<Checkpoints>>,
    /// Exact states near the screen, in order, so that scrolling does not lex a whole
    /// checkpoint block again for each frame.
    recent: Vec<(u64, State)>,
    /// Edited places `(start, end)` in order. Checkpoints after a start may be wrong.
    suspects: Vec<(u64, u64)>,
    /// The suspects were looked at when there were this many checkpoints, in vain.
    checked: Option<usize>,
    budget: LexerBudget,
    /// Lexing for the current screen.
    meter: Meter,
}

impl Syntax {
    pub fn new(language: Language, interval: u64, budget: LexerBudget) -> Self {
        Self {
            language,
            interval,
            checkpoints: Arc::new(Mutex::new(Checkpoints {
                states: vec![language.start()],
                end: language.start(),
                too_slow: false,
            })),
            recent: Vec::new(),
            suspects: Vec::new(),
            checked: None,
            budget,
            meter: Meter::default(),
        }
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn set_budget(&mut self, budget: LexerBudget) {
        self.budget = budget;
    }

    /// Lexing from now on is for a new screen, which gets a budget of its own.
    pub fn start_screen(&mut self) {
        self.meter = Meter::default();
    }

    /// Whether lexing took longer than its budget, for this screen or in the scan. Once
    /// it has, it stays so.
    pub fn is_too_slow(&self) -> bool {
        let mut checkpoints = lock(&self.checkpoints);
        if !self.budget.allows(self.meter) {
            // Also stops the scan from lexing.
            checkpoints.too_slow = true;
        }
        checkpoints.too_slow
    }

    /// The screen is over budget already, so further lexing for it is in vain.
    fn is_over(&self) -> bool {
        !self.budget.allows(self.meter)
    }

    /// The tokens in `bytes`, timed against the budget.
    pub fn tokens(&mut self, state: State, bytes: &[u8]) -> Vec<Token> {
        let (language, clock) = (self.language, &*self.budget.clock);
        self.meter
            .time(clock, bytes.len(), || language.tokens(state, bytes))
    }

    /// The state after `bytes`, timed against the budget.
    fn advance(&mut self, state: State, bytes: &[u8]) -> State {
        let (language, clock) = (self.language, &*self.budget.clock);
        self.meter
            .time(clock, bytes.len(), || language.advance(state, bytes))
    }

    /// `old` bytes at `at` were replaced by `new` bytes.
    pub fn changed(&mut self, at: u64, old: u64, new: u64) {
        self.recent.retain(|(offset, _)| *offset <= at);
        self.checked = None;
        // Suspects that touch the edit become part of it.
        let mut edit = (at, at + new);
        self.suspects.retain_mut(|(start, end)| {
            if *end < at {
                return true;
            }
            if *start > at + old {
                *start = *start - old + new;
                *end = *end - old + new;
                return true;
            }
            edit.0 = edit.0.min(*start);
            if *end > at + old {
                edit.1 = edit.1.max(*end - old + new);
            }
            false
        });
        let i = self.suspects.partition_point(|s| s.0 < edit.0);
        self.suspects.insert(i, edit);
        if self.suspects.len() > MAX_SUSPECTS {
            // A larger suspect is always right, only less likely to be cleared.
            if let Some((_, end)) = self.suspects.pop()
                && let Some(last) = self.suspects.last_mut()
            {
                last.1 = end;
            }
        }
    }

    /// The state at `offset`, and whether it is certain.
    pub fn state_at(
        &mut self,
        io: &IoCtx,
        doc: &mut Document,
        offset: u64,
    ) -> io::Result<(State, bool)> {
        if self.language.is_line_local()
            && let Some(state) = self.state_from_line(io, doc, offset)?
        {
            return Ok((state, true));
        }
        self.check_suspects(io, doc)?;
        if !self.is_over()
            && let Some(state) = self.exact_state(io, doc, offset)?
        {
            return Ok((state, true));
        }
        if self.is_over() {
            return Ok((self.language.start(), false));
        }
        let guess = self.state_from_line(io, doc, offset)?;
        Ok((guess.unwrap_or(self.language.start()), false))
    }

    fn check_suspects(&mut self, io: &IoCtx, doc: &mut Document) -> io::Result<()> {
        let known = lock(&self.checkpoints).states.len();
        for _ in 0..MAX_CHECKS {
            if self.checked == Some(known) {
                break;
            }
            let Some(&(start, _)) = self.suspects.first() else {
                break;
            };
            let Some(mut state) = self.exact_state(io, doc, start)? else {
                self.checked = Some(known);
                break;
            };
            let Some((at, expected)) = self.checkpoint_after(doc, start) else {
                if doc.index().is_complete() && doc.size() - start <= 2 * self.interval {
                    // No checkpoint is left to distrust.
                    self.suspects.clear();
                }
                self.checked = Some(known);
                break;
            };
            let mut from = start;
            while from < at {
                let to = from.saturating_add(STRIDE).min(at);
                state = self.advance(state, &doc.read(io, from..to)?);
                if self.is_over() {
                    return Ok(());
                }
                from = to;
            }
            if state != expected {
                self.checked = Some(known);
                break;
            }
            // This checkpoint is right. Others within a large edit may not be.
            self.suspects.retain_mut(|(start, end)| {
                *start = (*start).max(at + 1);
                *start <= *end
            });
        }
        Ok(())
    }

    /// The first checkpoint at or after `offset`.
    fn checkpoint_after(&self, doc: &Document, offset: u64) -> Option<(u64, State)> {
        let checkpoints = lock(&self.checkpoints);
        let reach = offset.saturating_add(2 * self.interval);
        doc.runs(offset..reach).iter().find_map(|run| {
            let original = run.original?;
            let k = original.div_ceil(self.interval);
            let at = k * self.interval - original;
            let state = checkpoints.states.get(k as usize)?;
            (at <= run.len).then_some((run.at + at, *state))
        })
    }

    /// The last checkpoint at or before `offset` that no edit has made doubtful.
    fn checkpoint_before(&self, doc: &Document, offset: u64) -> Option<(u64, State)> {
        let from = offset.saturating_sub(2 * self.interval);
        let start = (from == 0).then(|| (0, self.language.start()));
        // A checkpoint right at an edit can belong to the bytes after it.
        let end = match self.suspects.first() {
            Some((first, _)) if *first <= offset => match first.checked_sub(1) {
                Some(end) => end,
                None => return start,
            },
            _ => offset,
        };
        let checkpoints = lock(&self.checkpoints);
        let runs = doc.runs(from..end);
        let found = runs.iter().rev().find_map(|run| {
            let original = run.original?;
            let k = (original + run.len) / self.interval;
            let at = (k * self.interval).checked_sub(original)?;
            let state = checkpoints.states.get(k as usize)?;
            Some((run.at + at, *state))
        });
        found.or(start)
    }

    /// Lexes from the nearest certain state before `offset`, if one is near enough.
    fn exact_state(
        &mut self,
        io: &IoCtx,
        doc: &mut Document,
        offset: u64,
    ) -> io::Result<Option<State>> {
        let near = self.recent.partition_point(|(at, _)| *at <= offset);
        let recent = near.checked_sub(1).map(|i| self.recent[i]);
        let recent = recent.filter(|(at, _)| offset - at <= 2 * self.interval);
        let checkpoint = self.checkpoint_before(doc, offset);
        let nearest = recent.into_iter().chain(checkpoint);
        let Some((mut at, mut state)) = nearest.max_by_key(|(at, _)| *at) else {
            return Ok(None);
        };
        if recent.is_some_and(|(recent, _)| recent == at) {
            self.recent.truncate(near);
        } else {
            self.recent.clear();
        }
        while at < offset {
            let to = (at + 1).next_multiple_of(STRIDE).min(offset);
            state = self.advance(state, &doc.read(io, at..to)?);
            if self.is_over() {
                return Ok(None);
            }
            at = to;
            if at.is_multiple_of(STRIDE) {
                if self.recent.len() == MAX_RECENT {
                    self.recent.remove(0);
                }
                self.recent.push((at, state));
            }
        }
        Ok(Some(state))
    }

    /// The state at `offset` if its line starts in the start state, or `None` if the
    /// line starts too far away.
    fn state_from_line(
        &mut self,
        io: &IoCtx,
        doc: &mut Document,
        offset: u64,
    ) -> io::Result<Option<State>> {
        let before = doc.read(io, offset.saturating_sub(LINE_REACH)..offset)?;
        let start = match before.iter().rposition(|b| *b == b'\n') {
            Some(newline) => newline + 1,
            None if offset <= LINE_REACH => 0,
            None => return Ok(None),
        };
        let state = self.language.start();
        Ok(Some(self.advance(state, &before[start..])))
    }
}

/// The background job that reads the whole file once: it fills the line index and
/// stores the lexer's state at each of its checkpoints.
#[derive(Debug)]
pub struct FileScan {
    lines: LineScan,
    syntax: Option<ScanSyntax>,
}

#[derive(Debug)]
struct ScanSyntax {
    language: Language,
    interval: u64,
    checkpoints: Arc<Mutex<Checkpoints>>,
    budget: LexerBudget,
}

impl FileScan {
    pub(crate) fn new(
        file: Arc<dyn FileHandle>,
        index: Arc<LineIndex>,
        syntax: Option<&Syntax>,
    ) -> Self {
        Self {
            lines: LineScan::new(file, index),
            syntax: syntax.map(|s| ScanSyntax {
                language: s.language,
                interval: s.interval,
                checkpoints: s.checkpoints.clone(),
                budget: s.budget.clone(),
            }),
        }
    }

    /// Scans up to 1 MiB. Returns `false` once the whole file is scanned. The caller
    /// cancels the job by not calling it again.
    pub fn step(&mut self, io: &IoCtx) -> io::Result<bool> {
        // Taken out, and put back only while the lexer keeps to its budget.
        let syntax = self.syntax.take();
        let Some(syntax) = syntax.filter(|s| !lock(&s.checkpoints).too_slow) else {
            return self.lines.step(io);
        };
        let ScanSyntax {
            language,
            interval,
            checkpoints,
            budget,
        } = &syntax;
        let mut meter = Meter::default();
        let more = self.lines.step_with(io, |at, bytes| {
            let state = lock(checkpoints).end;
            let lex = || language.advance(state, bytes);
            let state = meter.time(&*budget.clock, bytes.len(), lex);
            let mut checkpoints = lock(checkpoints);
            checkpoints.end = state;
            if (at + bytes.len() as u64).is_multiple_of(*interval) {
                checkpoints.states.push(state);
            }
        });
        if budget.allows(meter) {
            self.syntax = Some(syntax);
        } else {
            // The screens find out at the next one.
            lock(checkpoints).too_slow = true;
        }
        more
    }
}

fn lock(checkpoints: &Mutex<Checkpoints>) -> MutexGuard<'_, Checkpoints> {
    checkpoints.lock().unwrap_or_else(PoisonError::into_inner)
}
