//! What the status bar says about the caret and the file (FR-UI-2). None of it is needed
//! to show a screen, so it is a separate job with small steps.

use std::io;

use otworz_storage::IoCtx;
use otworz_text::charset::Charset;
use otworz_text::charset::detect::Detector;
use otworz_text::document::Version;
use otworz_text::line_index::{Count, count_newlines};

use crate::view::{FileView, PAGE_SIZE};

/// Columns are counted up to this far from the start of the line. Further on, the
/// position is given in bytes.
const COLUMN_REACH: u64 = 64 << 10;
/// Characters in a UTF-8 selection are counted up to this many bytes (FR-UI-14).
const SELECTION_REACH: u64 = 64 << 10;
/// How much of the start of the file decides its format (FR-ENC-5).
const SAMPLE: u64 = 1 << 20;

/// Size of a non-empty selection, for the status bar (FR-UI-14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionSize {
    /// Bytes in the selection.
    pub bytes: u64,
    /// Characters in the selection, or `None` if it is larger than the bounded count reach.
    pub chars: Option<u64>,
    /// Lines spanned by the selection (1 on a single line), exact or estimated.
    pub lines: Count,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaretPosition {
    pub offset: u64,
    /// 1-based. An estimate until the index gets there.
    pub line: Count,
    /// 1-based, in characters, as in [`Position::Line`](crate::Position::Line). `None` far
    /// into a long line.
    pub column: Option<u64>,
    /// Size of the selection when non-empty (FR-UI-14).
    pub selection: Option<SelectionSize>,
}

/// What the start of the file looks like. The bytes are never converted (ADR-0006).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub encoding: Encoding,
    /// `None` if the encoding is not known well enough to tell.
    pub line_ending: Option<LineEnding>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// With a byte order mark.
    Utf8Bom,
    /// Has a byte order mark of UTF-16. Not supported yet (FR-ENC-3).
    Utf16,
    /// Has bytes that are not valid UTF-8.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    /// Also if there is no line end yet.
    Lf,
    CrLf,
    /// Both of them. `crlf`: most are CRLF.
    Mixed {
        crlf: bool,
    },
    /// Only carriage returns, as on old Macs. They do not end a line here.
    Cr,
}

impl LineEnding {
    /// What a new line ends with.
    #[must_use]
    pub fn bytes(self) -> &'static [u8] {
        match self {
            Self::CrLf | Self::Mixed { crlf: true } => b"\r\n",
            Self::Lf | Self::Mixed { crlf: false } | Self::Cr => b"\n",
        }
    }
}

/// Looks at the start of the document piece by piece.
#[derive(Debug, Default)]
struct Sample {
    /// Bytes looked at.
    len: u64,
    last: Option<u8>,
    encoding: Option<Encoding>,
    newlines: u64,
    crlf: u64,
    returns: u64,
    detector: Detector,
}

impl Sample {
    /// Takes the next bytes, and returns how many of them were used: not a character that
    /// is cut at the end, unless the document ends there. It uses at least one of four.
    fn add(&mut self, bytes: &[u8], is_end: bool) -> usize {
        let first = match bytes {
            [0xef, 0xbb, 0xbf, ..] => Encoding::Utf8Bom,
            [0xff, 0xfe, ..] | [0xfe, 0xff, ..] => Encoding::Utf16,
            _ => Encoding::Utf8,
        };
        let encoding = self.encoding.get_or_insert(first);
        let mut used = bytes.len();
        if matches!(encoding, Encoding::Utf8 | Encoding::Utf8Bom)
            && let Err(e) = std::str::from_utf8(bytes)
        {
            if e.error_len().is_none() && !is_end {
                used = e.valid_up_to();
            } else {
                *encoding = Encoding::Other;
            }
        }
        let bytes = &bytes[..used];
        for i in memchr::memchr_iter(b'\n', bytes) {
            let before = i.checked_sub(1).map_or(self.last, |i| Some(bytes[i]));
            self.crlf += u64::from(before == Some(b'\r'));
        }
        self.newlines += count_newlines(bytes);
        self.returns += memchr::memchr_iter(b'\r', bytes).count() as u64;
        self.detector.add(bytes);
        self.last = bytes.last().copied().or(self.last);
        self.len += used as u64;
        used
    }

    fn format(&self) -> Format {
        let encoding = self.encoding.unwrap_or(Encoding::Utf8);
        let line_ending = match (self.newlines - self.crlf, self.crlf) {
            (0, 0) if self.returns > 0 => LineEnding::Cr,
            (_, 0) => LineEnding::Lf,
            (0, _) => LineEnding::CrLf,
            (lf, crlf) => LineEnding::Mixed { crlf: crlf > lf },
        };
        Format {
            encoding,
            line_ending: (encoding != Encoding::Utf16).then_some(line_ending),
        }
    }
}

/// What is known already.
#[derive(Debug, Default)]
pub(crate) struct Details {
    /// Exact, for this version and selection of the document.
    caret: Option<(Version, crate::edit::Selection, CaretPosition)>,
    sample: Sample,
    /// Of the last finished sample.
    format: Option<Format>,
    /// The start of the document has changed since then.
    outdated: bool,
}

impl Details {
    /// Columns count characters.
    pub fn charset_changed(&mut self) {
        self.caret = None;
    }

    pub fn changed(&mut self, at: u64) {
        if at < SAMPLE {
            self.sample = Sample::default();
            self.outdated = true;
        }
    }
}

impl FileView {
    /// Where the caret is, for the user.
    pub fn caret_position(&mut self, io: &IoCtx) -> io::Result<CaretPosition> {
        let selection = self.selection;
        let offset = selection.head;
        let version = self.doc.version();
        if let Some((of, sel, position)) = &self.details.caret
            && *sel == selection
            && of.is_same(&version)
        {
            return Ok(*position);
        }
        let line = match self.count_lines_to(io, offset)? {
            Count::Exact(n) => Count::Exact(n + 1),
            Count::Estimate(n) => Count::Estimate(n + 1),
        };
        let from = offset.saturating_sub(COLUMN_REACH);
        let before = self.doc.read(io, from..offset)?;
        let start = match memchr::memrchr(b'\n', &before) {
            Some(newline) => Some(newline + 1),
            None => (from == 0).then_some(0),
        };
        let sel_size = self.selection_size(io)?;
        let position = CaretPosition {
            offset,
            line,
            column: start.map(|start| self.charset.chars(&before[start..]).count() as u64 + 1),
            selection: sel_size,
        };
        let exact = matches!(line, Count::Exact(_))
            && sel_size.is_none_or(|s| matches!(s.lines, Count::Exact(_)));
        if exact {
            self.details.caret = Some((version, selection, position));
        }
        Ok(position)
    }

    /// Size of the current selection, if non-empty (FR-UI-14). Bounded by `SELECTION_REACH`.
    fn selection_size(&mut self, io: &IoCtx) -> io::Result<Option<SelectionSize>> {
        let range = self.selection.range();
        if range.is_empty() {
            return Ok(None);
        }
        let bytes = range.end - range.start;
        let chars = if self.charset != Charset::Utf8 {
            Some(bytes)
        } else if bytes <= SELECTION_REACH {
            let slice = self.doc.read(io, range.clone())?;
            Some(self.charset.chars(&slice).count() as u64)
        } else {
            None
        };
        let ends_nl = self
            .doc
            .read(io, range.end - 1..range.end)?
            .first()
            .copied()
            == Some(b'\n');
        let last = if ends_nl && range.end > range.start {
            range.end - 1
        } else {
            range.end
        };
        let a = self.count_lines_to(io, range.start)?;
        let b = self.count_lines_to(io, last)?;
        let lines = match (a, b) {
            (Count::Exact(a), Count::Exact(b)) => Count::Exact(b.saturating_sub(a) + 1),
            (Count::Exact(a) | Count::Estimate(a), Count::Exact(b) | Count::Estimate(b)) => {
                Count::Estimate(b.saturating_sub(a) + 1)
            }
        };
        Ok(Some(SelectionSize {
            bytes,
            chars,
            lines,
        }))
    }

    /// Looks at the next part of the start of the document. Returns the format once all of
    /// it is seen; call again if it is `None`.
    pub fn format(&mut self, io: &IoCtx) -> io::Result<Option<Format>> {
        if let (Some(format), false) = (self.details.format, self.details.outdated) {
            return Ok(Some(format));
        }
        let end = self.size().min(SAMPLE);
        let at = self.details.sample.len;
        let to = end.min(at + PAGE_SIZE);
        let bytes = self.doc.read(io, at..to)?;
        self.details.sample.add(&bytes, to == self.size());
        // A character can be cut at the end of the sample.
        if to < end {
            return Ok(None);
        }
        let sample = std::mem::take(&mut self.details.sample);
        let format = sample.format();
        self.detect_charset(&sample);
        self.details.format = Some(format);
        self.details.outdated = false;
        Ok(Some(format))
    }

    /// Reads the file in the charset that it seems to have, once and only if nobody else
    /// has decided (FR-ENC-7).
    fn detect_charset(&mut self, sample: &Sample) {
        let is_open_question = std::mem::take(&mut self.detects_charset);
        // What was typed is in UTF-8 and would turn into something else.
        if !is_open_question || sample.encoding != Some(Encoding::Other) || self.history.has_edits()
        {
            return;
        }
        if let Some(charset) = sample.detector.guess() {
            self.charset = charset;
            self.charset_is_detected = true;
            self.details.charset_changed();
        }
    }

    /// How the bytes are read, and whether that was found out and not chosen.
    #[must_use]
    pub fn charset(&self) -> (Charset, bool) {
        (self.charset, self.charset_is_detected)
    }

    /// What a new line ends with: what most lines at the start of the file end with
    /// (FR-ENC-5). After a change it can be a moment old.
    pub(crate) fn line_ending(&mut self, io: &IoCtx) -> io::Result<&'static [u8]> {
        let format = loop {
            if let Some(format) = self.details.format {
                break format;
            }
            self.format(io)?;
        };
        Ok(format.line_ending.unwrap_or(LineEnding::Lf).bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use otworz_testkit::SimFile;
    use otworz_text::cache::CacheBudget;
    use proptest::prelude::*;

    use super::*;
    use crate::{Action, Position, Request, Target};

    fn view(bytes: &[u8]) -> (FileView, IoCtx) {
        let file = Arc::new(SimFile::new(bytes));
        let view = FileView::new(file, CacheBudget::new(1 << 20));
        (view, IoCtx::for_background_thread())
    }

    fn format(bytes: &[u8]) -> Format {
        let (mut view, io) = view(bytes);
        finished(&mut view, &io)
    }

    fn finished(view: &mut FileView, io: &IoCtx) -> Format {
        loop {
            if let Some(format) = view.format(io).unwrap() {
                return format;
            }
        }
    }

    // covers: FR-UI-2, FR-ENC-2, FR-ENC-5
    #[test]
    fn tells_the_encoding_and_the_line_ending() {
        use Encoding::{Other, Utf8, Utf8Bom, Utf16};
        use LineEnding::{Cr, CrLf, Lf, Mixed};
        let cases: [(&[u8], Encoding, Option<LineEnding>); 12] = [
            (b"", Utf8, Some(Lf)),
            ("ż".as_bytes(), Utf8, Some(Lf)),
            (b"a\nb\n", Utf8, Some(Lf)),
            (b"a\r\nb\r\n", Utf8, Some(CrLf)),
            (b"a\r\nb\nc\n", Utf8, Some(Mixed { crlf: false })),
            (b"a\r\nb\r\nc\n", Utf8, Some(Mixed { crlf: true })),
            (b"a\rb\r", Utf8, Some(Cr)),
            (b"10%\r20%\r\ndone\r\n", Utf8, Some(CrLf)),
            (b"\xef\xbb\xbfa\r\n", Utf8Bom, Some(CrLf)),
            (b"\xff\xfea\0\r\0\n\0", Utf16, None),
            (b"caf\xe9\n", Other, Some(Lf)),
            (b"cut \xc5", Other, Some(Lf)),
        ];
        for (bytes, encoding, line_ending) in cases {
            let expected = Format {
                encoding,
                line_ending,
            };
            assert_eq!(format(bytes), expected, "{}", bytes.escape_ascii());
        }
    }

    // covers: FR-ENC-7
    #[test]
    fn the_charset_is_detected_once_and_not_after_changes() {
        const TEXT: &[u8] = b"\xcf\xf0\xe8\xe2\xe5\xf2, \xec\xe8\xf0\n";
        let look = |view: &mut FileView, io: &IoCtx| {
            while view.format(io).unwrap().is_none() {}
            view.charset()
        };
        let (mut seen, io) = view(TEXT);
        let before = seen.version();
        assert_eq!(look(&mut seen, &io), (Charset::Windows1251, true));
        assert!(seen.version().is_same(&before), "the file stays as it is");
        seen.act(&io, Action::Type("ж".to_owned())).unwrap();
        assert_eq!(seen.doc.read(&io, 0..1).unwrap(), b"\xe6");
        assert_eq!(look(&mut seen, &io), (Charset::Windows1251, true));

        // The choice of the user stays, also if it is UTF-8.
        let (mut chosen, io) = view(TEXT);
        chosen.act(&io, Action::SetCharset(Charset::Utf8)).unwrap();
        assert_eq!(look(&mut chosen, &io), (Charset::Utf8, false));

        // What was typed before would turn into something else.
        let (mut edited, io) = view(TEXT);
        edited.act(&io, Action::Type("ж".to_owned())).unwrap();
        assert_eq!(look(&mut edited, &io), (Charset::Utf8, false));

        let (mut plain, io) = view("Привет".as_bytes());
        assert_eq!(look(&mut plain, &io), (Charset::Utf8, false));
    }

    // covers: FR-ENC-5
    #[test]
    fn only_the_start_of_a_file_is_sampled() {
        let mut bytes = b"abcdefg\n".repeat(SAMPLE as usize / 8);
        // A character and a line ending on the border are not mistaken for something else.
        let border = bytes.len();
        bytes[border - 1] = 0xc5;
        bytes.extend(b"\xbc\r\n\xff");
        let plain = format(&bytes);
        assert_eq!(plain.encoding, Encoding::Utf8);
        assert_eq!(plain.line_ending, Some(LineEnding::Lf));
        bytes[border - 1] = b'\r';
        bytes[border] = b'\n';
        assert_eq!(format(&bytes), plain);
    }

    // covers: FR-UI-2
    #[test]
    fn changes_update_the_format() {
        let (mut view, io) = view(b"");
        assert_eq!(
            finished(&mut view, &io).line_ending,
            Some(LineEnding::Lf),
            "nothing is known yet"
        );
        view.act(&io, Action::Paste("a\r\nb".to_owned())).unwrap();
        let after = finished(&mut view, &io).line_ending;
        assert_eq!(after, Some(LineEnding::CrLf));
        view.act(&io, Action::Undo).unwrap();
        let undone = finished(&mut view, &io).line_ending;
        assert_eq!(undone, Some(LineEnding::Lf));
    }

    // covers: FR-UI-2, FR-VIEW-3
    #[test]
    fn far_into_a_long_line_there_is_no_column() {
        let mut bytes = b"one\n".to_vec();
        bytes.extend(vec![b'x'; 3 << 20]);
        let (mut view, io) = view(&bytes);
        let at = |view: &mut FileView, offset| {
            view.select(offset, false);
            view.caret_position(&io).unwrap()
        };
        let near = at(&mut view, 4 + 1000);
        assert_eq!((near.line, near.column), (Count::Exact(2), Some(1001)));
        let far = at(&mut view, 2 << 20);
        assert!(matches!(far.line, Count::Estimate(_)), "not counted yet");
        assert_eq!((far.column, far.offset), (None, 2 << 20));
        let mut scan = view.scan();
        while scan.step(&io).unwrap() {}
        assert_eq!(at(&mut view, 2 << 20).line, Count::Exact(2));
    }

    fn text() -> impl Strategy<Value = Vec<u8>> {
        let piece = prop::sample::select(vec![
            "a",
            "\n",
            "\r\n",
            "\r",
            "ż",
            "世",
            "🎉",
            "\t",
            "long words ",
        ]);
        let piece = prop_oneof![
            6 => piece.prop_map(|s| s.as_bytes().to_vec()),
            1 => any::<u8>().prop_map(|b| vec![b]),
        ];
        prop::collection::vec(piece, 0..60).prop_map(|p| p.concat())
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(256))]
        /// Cutting the sample anywhere does not change the result.
        #[test]
        fn the_sample_can_be_cut_anywhere(
            bytes in text(),
            cuts in prop::collection::vec(4..20_usize, 1..10),
        ) {
            let mut whole = Sample::default();
            whole.add(&bytes, true);
            let mut sample = Sample::default();
            let (mut at, mut cuts) = (0, cuts.iter().cycle());
            while at < bytes.len() {
                let to = bytes.len().min(at + cuts.next().unwrap());
                at += sample.add(&bytes[at..to], to == bytes.len());
            }
            prop_assert_eq!(sample.format(), whole.format());
        }

        // covers: FR-UI-2, FR-VIEW-7
        /// Going to the shown line and column leads back to the same place, also after
        /// edits and with the screen somewhere else.
        #[test]
        fn the_shown_position_leads_back(
            before in text(),
            typed in text(),
            charset in prop::sample::select(&Charset::ALL[..]),
            places in prop::collection::vec(any::<prop::sample::Index>(), 4),
        ) {
            let (mut view, io) = view(&before);
            let mut scan = view.scan();
            while scan.step(&io).unwrap() {}
            let mut model = before;
            // Only what exists in the charset can be typed.
            let typed = charset.decode(&typed).replace('\u{fffd}', "?");
            view.act(&io, Action::SetCharset(charset)).unwrap();
            let at = places[0].index(model.len() + 1);
            view.caret_position(&io).unwrap();
            view.select(at as u64, false);
            view.act(&io, Action::Paste(typed.clone())).unwrap();
            model.splice(at..at, charset.encode(&typed).unwrap().into_owned());
            let screen = |target| Request {
                generation: 1,
                target,
                visible: 3,
                wrap: None,
                tab_width: 4,
                show_whitespace: false,
                needle: None,
                mark: None,
            };
            for place in &places[1..] {
                // Somewhere a caret can be: at the start of a character.
                let wanted = place.index(model.len() + 1);
                let lengths = charset.chars(&model).map(|(_, len)| len).chain([0]);
                let starts = lengths.scan(0, |at, len| Some(std::mem::replace(at, *at + len)));
                let at = starts.take_while(|at| *at <= wanted).last().unwrap();
                let anchor = places[0].index(model.len() + 1) as u64;
                view.viewport(&io, &screen(Target::Rows { anchor, delta: 0 })).unwrap();
                view.select(at as u64, false);
                let shown = view.caret_position(&io).unwrap();
                let line_start = model[..at].iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
                let column = charset.chars(&model[line_start..at]).count() as u64 + 1;
                prop_assert_eq!(shown, CaretPosition {
                    offset: at as u64,
                    line: Count::Exact(count_newlines(&model[..at]) + 1),
                    column: Some(column),
                    selection: None,
                });
                let Count::Exact(line) = shown.line else { unreachable!() };
                let position = Position::Line { line, column: shown.column };
                view.viewport(&io, &screen(Target::Position(position))).unwrap();
                prop_assert_eq!(view.selection.head, at as u64);
            }
        }
    }
}
