//! Schedules the search jobs of one file on its search thread.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use otworz_search::{Direction, FindAll, FindOne, Found, Matches, Needle, Step};
use otworz_text::IoCtx;
use otworz_text::snapshot::Snapshot;

/// One search: what to look for, and the matches counted so far.
#[derive(Debug)]
pub struct Search {
    pub needle: Arc<Needle>,
    pub matches: Matches,
    /// Bytes examined for the match the user is waiting for.
    examined: AtomicU64,
}

impl Search {
    #[must_use]
    pub fn new(needle: Needle) -> Arc<Self> {
        Arc::new(Self {
            needle: Arc::new(needle),
            matches: Matches::default(),
            examined: AtomicU64::new(0),
        })
    }

    /// The same search from the start, because the document has changed.
    #[must_use]
    pub fn again(old: &Self) -> Arc<Self> {
        Arc::new(Self {
            needle: old.needle.clone(),
            matches: Matches::default(),
            examined: AtomicU64::new(0),
        })
    }

    /// Bytes examined by the job that has got furthest, to show progress.
    #[must_use]
    pub fn examined(&self) -> u64 {
        self.examined.load(Relaxed).max(self.matches.scanned())
    }
}

/// Asks for the match nearest to a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Find {
    /// Identifies the request, so that replies to older ones can be dropped.
    pub id: u64,
    pub from: u64,
    pub direction: Direction,
}

/// Everything the search thread should be doing. It replaces the previous command, so
/// an unread one can be overwritten.
#[derive(Clone, Debug, Default)]
pub struct SearchCommand {
    /// `None` stops searching.
    pub search: Option<Arc<Search>>,
    pub find: Option<Find>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SearchStep {
    /// Nothing left to do.
    Idle,
    More,
    Found {
        id: u64,
        found: Option<Found>,
    },
}

/// Runs on the search thread. The match the user is waiting for always goes before
/// counting the rest, and counting answers it where it can, so that a text that does
/// not occur is not looked for twice in the same bytes.
#[derive(Debug)]
pub struct SearchTask {
    doc: Snapshot,
    search: Option<Arc<Search>>,
    one: Option<(Find, FindOne)>,
    all: Option<FindAll>,
}

impl SearchTask {
    #[must_use]
    pub fn new(doc: Snapshot) -> Self {
        Self {
            doc,
            search: None,
            one: None,
            all: None,
        }
    }

    /// The document has changed. Applies from the next [`set`](Self::set) on.
    pub fn set_document(&mut self, doc: Snapshot) {
        self.doc = doc;
        self.search = None;
    }

    pub fn set(&mut self, command: SearchCommand) {
        let SearchCommand { search, find } = command;
        let same = match (&self.search, &search) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            _ => false,
        };
        if !same {
            self.all = search.is_some().then(|| FindAll::new(self.doc.clone()));
        }
        if let (Some(search), Some(_)) = (&search, &find) {
            search.examined.store(0, Relaxed);
        }
        self.search = search;
        self.one = find.map(|f| (f, FindOne::new(self.doc.clone(), f.from, f.direction)));
    }

    /// Does one bounded piece of work. After an error the search has stopped.
    pub fn step(&mut self, io: &IoCtx) -> io::Result<SearchStep> {
        let result = self.try_step(io);
        if result.is_err() {
            (self.one, self.all) = (None, None);
        }
        result
    }

    fn try_step(&mut self, io: &IoCtx) -> io::Result<SearchStep> {
        let Some(search) = &self.search else {
            return Ok(SearchStep::Idle);
        };
        if let Some((find, job)) = &mut self.one {
            let Find {
                id,
                from,
                direction,
            } = *find;
            let matches = &search.matches;
            let mut answer = matches.find(from, direction);
            if direction == Direction::Forward && self.all.is_some() && answer.is_none() {
                let around = job.went_around();
                if around && let Some(Some(first)) = matches.find(0, direction) {
                    answer = Some(Some(Found {
                        wrapped: true,
                        ..first
                    }));
                } else if around || (matches.scanned() >= from && matches.keeps_all()) {
                    return self.count(io);
                }
            }
            if answer.is_none() {
                if let Step::Done(found) = job.step(io, &search.needle)? {
                    answer = Some(found);
                }
                search.examined.store(job.examined(), Relaxed);
            }
            return Ok(match answer {
                None => SearchStep::More,
                Some(found) => {
                    self.one = None;
                    SearchStep::Found { id, found }
                }
            });
        }
        self.count(io)
    }

    fn count(&mut self, io: &IoCtx) -> io::Result<SearchStep> {
        let (Some(search), Some(job)) = (&self.search, &mut self.all) else {
            return Ok(SearchStep::Idle);
        };
        if !job.step(io, &search.needle, &search.matches)? {
            self.all = None;
        }
        Ok(SearchStep::More)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use otworz_testkit::SimFile;
    use otworz_text::charset::Charset;
    use proptest::prelude::*;

    fn search(text: &str) -> Arc<Search> {
        Search::new(Needle::new(text, true, Charset::Utf8).unwrap())
    }

    fn find(id: u64, from: u64) -> Option<Find> {
        Some(Find {
            id,
            from,
            direction: Direction::Forward,
        })
    }

    // covers: FR-FIND-3
    #[test]
    fn the_wanted_match_comes_before_counting() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::repeating(b"one two\n", 4 << 20));
        let mut task = SearchTask::new(Snapshot::new(file));
        assert_eq!(task.step(&io).unwrap(), SearchStep::Idle);

        let one = search("one");
        task.set(SearchCommand {
            search: Some(one.clone()),
            find: find(1, 1),
        });
        let range = 8..11;
        let found = Some(Found {
            range,
            wrapped: false,
        });
        assert_eq!(task.step(&io).unwrap(), SearchStep::Found { id: 1, found });
        assert_eq!(one.matches.count(), 0);
        assert_eq!(task.step(&io).unwrap(), SearchStep::More);
        let counted = one.matches.count();
        assert!(counted > 0);

        // Asking for another match of the same search keeps the count.
        task.set(SearchCommand {
            search: Some(one.clone()),
            find: find(2, 100),
        });
        assert!(matches!(
            task.step(&io).unwrap(),
            SearchStep::Found { id: 2, .. }
        ));
        while task.step(&io).unwrap() != SearchStep::Idle {}
        assert!(one.matches.is_complete());
        assert_eq!(one.matches.count(), (4 << 20) / 8);

        // A different search starts over, and stopping stops.
        let two = search("two");
        task.set(SearchCommand {
            search: Some(two.clone()),
            find: None,
        });
        assert_eq!(task.step(&io).unwrap(), SearchStep::More);
        task.set(SearchCommand::default());
        assert_eq!(task.step(&io).unwrap(), SearchStep::Idle);
        assert!(!two.matches.is_complete());
    }

    #[test]
    fn an_error_stops_the_search_instead_of_repeating() {
        let io = IoCtx::for_background_thread();
        let file = Arc::new(SimFile::repeating(b"one two\n", 4 << 20));
        let mut task = SearchTask::new(Snapshot::new(file.clone()));
        file.truncate(10);
        task.set(SearchCommand {
            search: Some(search("x")),
            find: find(1, 0),
        });
        assert!(task.step(&io).is_err());
        assert_eq!(task.step(&io).unwrap(), SearchStep::Idle);
    }

    /// Looking for a match and counting all of them do not read the file twice.
    #[test]
    fn text_that_does_not_occur_is_read_for_once() {
        let io = IoCtx::for_background_thread();
        let size = 8 << 20;
        for (from, at_most) in [(0, size), (size / 2, size + size / 2)] {
            let file = Arc::new(SimFile::repeating(b"one two\n", size));
            let mut task = SearchTask::new(Snapshot::new(file.clone()));
            task.set(SearchCommand {
                search: Some(search("three")),
                find: find(1, from),
            });
            while task.step(&io).unwrap() != (SearchStep::Found { id: 1, found: None }) {}
            assert_eq!(task.step(&io).unwrap(), SearchStep::Idle);
            let read = file.bytes_read();
            assert!(read <= at_most + 1000, "read {read} from {from}");
        }
    }

    proptest! {
        #![proptest_config(otworz_testkit::proptest_config(48))]

        /// Whichever job answers, the answer is the same as without counting.
        // covers: FR-FIND-1
        #[test]
        fn answers_do_not_depend_on_counting_progress(
            rare in prop::collection::vec(0..(3u64 << 20), 0..4),
            from in 0..(3u64 << 20),
            steps in 0..6usize,
            forward in any::<bool>(),
        ) {
            let io = IoCtx::for_background_thread();
            let mut bytes = vec![b'.'; 3 << 20];
            for at in rare {
                let at = (at as usize).min(bytes.len() - 3);
                bytes[at..at + 3].copy_from_slice(b"hit");
            }
            let doc = Snapshot::new(Arc::new(SimFile::new(&bytes)));
            let direction = if forward { Direction::Forward } else { Direction::Backward };
            let hit = search("hit");
            let mut alone = FindOne::new(doc.clone(), from, direction);
            let expected = loop {
                if let Step::Done(found) = alone.step(&io, &hit.needle).unwrap() {
                    break found;
                }
            };
            let mut task = SearchTask::new(doc);
            task.set(SearchCommand { search: Some(hit.clone()), find: None });
            for _ in 0..steps {
                task.step(&io).unwrap();
            }
            let find = Some(Find { id: 7, from, direction });
            task.set(SearchCommand { search: Some(hit), find });
            let found = loop {
                if let SearchStep::Found { id: 7, found } = task.step(&io).unwrap() {
                    break found;
                }
            };
            prop_assert_eq!(found, expected);
        }
    }
}
