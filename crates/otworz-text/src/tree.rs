//! Persistent (copy-on-write) B+tree of pieces (docs/architecture.md §4.3, spike S2).
//!
//! Invariants, checked by the tests after every edit:
//! - all leaves are at the same depth;
//! - every node except the root is non-empty, and no node holds more than `max` items;
//! - no piece has length 0;
//! - every node's summary equals the sum of its items' summaries;
//! - the pieces of the original file are in the order of the file, and no byte of it is
//!   in two pieces. In-place saving relies on this.
//!
//! Nodes are `Arc`-shared. Edits use `Arc::make_mut`, so a tree that is not shared
//! with a snapshot is mutated in place, and a shared path is copied once.

use std::sync::Arc;

/// Newline count not known, because that part of the file is not scanned yet.
pub const UNKNOWN: u64 = u64::MAX;

/// Bits of a piece's start that say where it is stored (ADR-0028): two for the kind of
/// source, then the number of a transform, then the offset.
const KIND_SHIFT: u32 = 62;
const NUMBER_SHIFT: u32 = 52;
const ADDED: u64 = 1;
const TRANSFORMED: u64 = 2;
/// Offsets in a source are below this: 4 PiB.
pub const MAX_OFFSET: u64 = 1 << NUMBER_SHIFT;
/// Transforms that the pieces of one version can name (ADR-0028).
pub const MAX_TRANSFORMS: usize = 1 << (KIND_SHIFT - NUMBER_SHIFT);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Original,
    Added,
    /// The output of the transform with this number.
    Transformed(u16),
}

/// A byte range in one source. 24 bytes: where it is stored is in the top bits of
/// `tagged_start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    tagged_start: u64,
    len: u64,
    newlines: u64,
}

/// Counts newlines in `[start, start + len)` of a source, or returns [`UNKNOWN`].
pub type NewlineFn<'a> = dyn FnMut(Source, u64, u64) -> u64 + 'a;

/// The most pieces per leaf and children per internal node (spike S2).
const FAN_OUT: usize = 32;

/// Items a node can hold transiently before it is split: a mid-piece split adds two.
fn node_capacity(max: usize) -> usize {
    max + 2
}

fn add_nl(a: u64, b: u64) -> u64 {
    if a == UNKNOWN || b == UNKNOWN {
        UNKNOWN
    } else {
        a + b
    }
}

impl Piece {
    pub fn new(source: Source, start: u64, len: u64, newlines: u64) -> Self {
        debug_assert!(start < MAX_OFFSET);
        let tag = match source {
            Source::Original => 0,
            Source::Added => ADDED << KIND_SHIFT,
            Source::Transformed(n) => {
                debug_assert!((n as usize) < MAX_TRANSFORMS);
                TRANSFORMED << KIND_SHIFT | u64::from(n) << NUMBER_SHIFT
            }
        };
        Self {
            tagged_start: start | tag,
            len,
            newlines,
        }
    }
    pub fn source(&self) -> Source {
        match self.tagged_start >> KIND_SHIFT {
            0 => Source::Original,
            ADDED => Source::Added,
            _ => Source::Transformed(
                ((self.tagged_start >> NUMBER_SHIFT) as usize % MAX_TRANSFORMS) as u16,
            ),
        }
    }
    pub fn start(&self) -> u64 {
        self.tagged_start % MAX_OFFSET
    }
    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    fn summary(&self) -> Summary {
        Summary {
            bytes: self.len,
            newlines: self.newlines,
        }
    }

    fn count(&self, nl: &mut NewlineFn) -> u64 {
        match self.newlines {
            UNKNOWN => nl(self.source(), self.start(), self.len),
            known => known,
        }
    }

    /// Splits at `at` (0 < at < len). Counts newlines in one half if the total is known.
    fn split(&self, at: u64, nl: &mut NewlineFn) -> (Piece, Piece) {
        debug_assert!(at > 0 && at < self.len);
        let (src, s) = (self.source(), self.start());
        let (mut l, mut r) = (UNKNOWN, UNKNOWN);
        if at <= self.len - at || self.newlines == UNKNOWN {
            l = nl(src, s, at);
        }
        if l == UNKNOWN {
            r = nl(src, s + at, self.len - at);
        }
        if self.newlines != UNKNOWN {
            if l != UNKNOWN {
                r = self.newlines - l;
            } else if r != UNKNOWN {
                l = self.newlines - r;
            }
        }
        (
            Piece::new(src, s, at, l),
            Piece::new(src, s + at, self.len - at, r),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub bytes: u64,
    pub newlines: u64,
}

impl Summary {
    fn add(self, o: Summary) -> Summary {
        Summary {
            bytes: self.bytes + o.bytes,
            newlines: add_nl(self.newlines, o.newlines),
        }
    }
}

#[derive(Clone, Debug)]
enum Node {
    Leaf {
        summary: Summary,
        pieces: Vec<Piece>,
    },
    Internal {
        summary: Summary,
        children: Vec<Arc<Node>>,
    },
}

impl Node {
    fn empty_leaf(max: usize) -> Node {
        Node::Leaf {
            summary: Summary::default(),
            pieces: Vec::with_capacity(node_capacity(max)),
        }
    }

    fn summary(&self) -> Summary {
        match self {
            Node::Leaf { summary, .. } | Node::Internal { summary, .. } => *summary,
        }
    }

    fn items(&self) -> usize {
        match self {
            Node::Leaf { pieces, .. } => pieces.len(),
            Node::Internal { children, .. } => children.len(),
        }
    }

    fn recompute(&mut self) {
        match self {
            Node::Leaf { summary, pieces } => {
                *summary = pieces
                    .iter()
                    .fold(Summary::default(), |a, p| a.add(p.summary()));
            }
            Node::Internal { summary, children } => {
                *summary = children
                    .iter()
                    .fold(Summary::default(), |a, c| a.add(c.summary()));
            }
        }
    }

    /// Moves the upper half of the items into a new sibling. Both halves end with
    /// exactly `node_capacity(max)` slots, so a transient overflow does not leave
    /// doubled allocations behind.
    fn split_off_half(&mut self, max: usize) -> Node {
        let cap = node_capacity(max);
        let mut right = match self {
            Node::Leaf { pieces, .. } => {
                let mid = pieces.len() / 2;
                let mut v = Vec::with_capacity(cap.max(pieces.len() - mid));
                v.extend(pieces.drain(mid..));
                pieces.shrink_to(cap);
                Node::Leaf {
                    summary: Summary::default(),
                    pieces: v,
                }
            }
            Node::Internal { children, .. } => {
                let mid = children.len() / 2;
                let mut v = Vec::with_capacity(cap.max(children.len() - mid));
                v.extend(children.drain(mid..));
                children.shrink_to(cap);
                Node::Internal {
                    summary: Summary::default(),
                    children: v,
                }
            }
        };
        self.recompute();
        right.recompute();
        right
    }

    /// Appends the items of a sibling at the same depth.
    fn append(&mut self, other: Node) {
        match (self, other) {
            (Node::Leaf { pieces, .. }, Node::Leaf { pieces: o, .. }) => pieces.extend(o),
            (Node::Internal { children, .. }, Node::Internal { children: o, .. }) => {
                children.extend(o)
            }
            _ => unreachable!("siblings are always at the same depth"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Tree {
    root: Arc<Node>,
    max: usize,
}

enum LeafAction {
    Extend(usize),
    InsertAt(usize),
    SplitAt(usize, u64),
}

impl Tree {
    pub fn new() -> Self {
        Self::with_fan_out(FAN_OUT)
    }

    fn with_fan_out(max: usize) -> Self {
        assert!(max >= 4, "fan-out must be at least 4");
        Self {
            root: Arc::new(Node::empty_leaf(max)),
            max,
        }
    }

    pub fn summary(&self) -> Summary {
        self.root.summary()
    }

    pub fn len(&self) -> u64 {
        self.summary().bytes
    }

    pub fn insert(&mut self, offset: u64, piece: Piece, nl: &mut NewlineFn) {
        assert!(
            offset <= self.len(),
            "insert offset {offset} beyond {}",
            self.len()
        );
        if piece.is_empty() {
            return;
        }
        if let Some(sibling) = insert_rec(&mut self.root, offset, piece, self.max, nl) {
            self.grow(sibling);
        }
    }

    pub fn delete(&mut self, start: u64, end: u64, nl: &mut NewlineFn) {
        assert!(
            start <= end && end <= self.len(),
            "bad delete range {start}..{end}"
        );
        if start == end {
            return;
        }
        if let Some(sibling) = delete_rec(&mut self.root, start, end, self.max, nl) {
            self.grow(sibling);
        }
        // Collapse single-child roots; replace an empty internal root with a leaf.
        loop {
            let next = match &*self.root {
                Node::Internal { children, .. } if children.len() == 1 => children[0].clone(),
                Node::Internal { children, .. } if children.is_empty() => {
                    Arc::new(Node::empty_leaf(self.max))
                }
                _ => break,
            };
            self.root = next;
        }
    }

    fn grow(&mut self, sibling: Arc<Node>) {
        let left = std::mem::replace(&mut self.root, Arc::new(Node::empty_leaf(self.max)));
        let mut children = Vec::with_capacity(node_capacity(self.max));
        children.push(left);
        children.push(sibling);
        let mut root = Node::Internal {
            summary: Summary::default(),
            children,
        };
        root.recompute();
        self.root = Arc::new(root);
    }

    /// Newlines before `offset`, or [`UNKNOWN`].
    pub fn newlines_before(&self, offset: u64, nl: &mut NewlineFn) -> u64 {
        let mut node = &*self.root;
        let mut left = offset;
        let mut sum = 0;
        loop {
            match node {
                Node::Internal { children, .. } => {
                    let mut next = None;
                    for c in children {
                        let s = c.summary();
                        if left < s.bytes {
                            next = Some(c);
                            break;
                        }
                        left -= s.bytes;
                        sum = add_nl(sum, count_all(c, nl));
                    }
                    let Some(c) = next else { return sum };
                    node = c;
                }
                Node::Leaf { pieces, .. } => {
                    for p in pieces {
                        if left == 0 {
                            break;
                        }
                        let len = left.min(p.len);
                        let part = Piece::new(p.source(), p.start(), len, UNKNOWN);
                        let part = if len == p.len { *p } else { part };
                        sum = add_nl(sum, part.count(nl));
                        left -= len;
                    }
                    return sum;
                }
            }
        }
    }

    /// The piece that contains the `n`th newline (from 1), as `(piece, offset of the
    /// piece, number of the newline within it)`. `None` if there are fewer, or if the
    /// counts before it are not known.
    pub fn find_newline(&self, n: u64, nl: &mut NewlineFn) -> Option<(Piece, u64, u64)> {
        let mut node = &*self.root;
        let (mut left, mut offset) = (n, 0);
        'down: loop {
            match node {
                Node::Internal { children, .. } => {
                    for c in children {
                        let count = count_all(c, nl);
                        // An unknown part may still contain it.
                        if count == UNKNOWN || left <= count {
                            node = c;
                            continue 'down;
                        }
                        left -= count;
                        offset += c.summary().bytes;
                    }
                    return None;
                }
                Node::Leaf { pieces, .. } => {
                    for p in pieces {
                        let count = p.count(nl);
                        if count == UNKNOWN || left <= count {
                            return Some((*p, offset, left));
                        }
                        left -= count;
                        offset += p.len;
                    }
                    return None;
                }
            }
        }
    }

    /// Fills in the counts that were not known.
    pub fn count_unknown(&mut self, nl: &mut NewlineFn) {
        fn fill(node: &mut Arc<Node>, nl: &mut NewlineFn) {
            if node.summary().newlines != UNKNOWN {
                return;
            }
            let node = Arc::make_mut(node);
            match node {
                Node::Leaf { pieces, .. } => {
                    pieces.iter_mut().for_each(|p| p.newlines = p.count(nl))
                }
                Node::Internal { children, .. } => children.iter_mut().for_each(|c| fill(c, nl)),
            }
            node.recompute();
        }
        fill(&mut self.root, nl);
    }

    /// Calls `f(piece, from, len)` for each piece overlapping `[start, end)`, where
    /// `[from, from + len)` is the overlapping part relative to the piece.
    pub fn for_each_in(&self, start: u64, end: u64, f: &mut dyn FnMut(Piece, u64, u64)) {
        if start < end {
            visit(&self.root, start, end, 0, f);
        }
    }

    #[cfg(test)]
    pub fn check_invariants(&self) -> Result<(), String> {
        fn check(n: &Node, max: usize, is_root: bool) -> Result<usize, String> {
            if n.items() > max {
                return Err(format!("node has {} items > max {max}", n.items()));
            }
            if !is_root && n.items() == 0 {
                return Err("empty non-root node".into());
            }
            let mut copy = n.clone();
            copy.recompute();
            if copy.summary() != n.summary() {
                return Err(format!(
                    "stale summary {:?} != {:?}",
                    n.summary(),
                    copy.summary()
                ));
            }
            match n {
                Node::Leaf { pieces, .. } => {
                    if pieces.iter().any(|p| p.is_empty()) {
                        return Err("zero-length piece".into());
                    }
                    Ok(1)
                }
                Node::Internal { children, .. } => {
                    let depths = children
                        .iter()
                        .map(|c| check(c, max, false))
                        .collect::<Result<Vec<_>, _>>()?;
                    if depths.windows(2).any(|w| w[0] != w[1]) {
                        return Err(format!("uneven depths {depths:?}"));
                    }
                    Ok(depths.first().copied().unwrap_or(0) + 1)
                }
            }
        }
        check(&self.root, self.max, true).map(|_| ())
    }
}

fn count_all(node: &Node, nl: &mut NewlineFn) -> u64 {
    match (node.summary().newlines, node) {
        (UNKNOWN, Node::Leaf { pieces, .. }) => {
            pieces.iter().fold(0, |sum, p| add_nl(sum, p.count(nl)))
        }
        (UNKNOWN, Node::Internal { children, .. }) => children
            .iter()
            .fold(0, |sum, c| add_nl(sum, count_all(c, nl))),
        (known, _) => known,
    }
}

fn insert_rec(
    node: &mut Arc<Node>,
    offset: u64,
    piece: Piece,
    max: usize,
    nl: &mut NewlineFn,
) -> Option<Arc<Node>> {
    let n = Arc::make_mut(node);
    match n {
        Node::Leaf { pieces, .. } => {
            let mut action = LeafAction::InsertAt(pieces.len());
            let mut acc = 0;
            for (i, p) in pieces.iter().enumerate() {
                let end = acc + p.len;
                if offset == end {
                    // Typing: extend a piece that ends exactly where the new bytes
                    // were appended to the add log.
                    let contiguous = p.source() == Source::Added
                        && piece.source() == Source::Added
                        && p.start() + p.len == piece.start();
                    action = if contiguous {
                        LeafAction::Extend(i)
                    } else {
                        LeafAction::InsertAt(i + 1)
                    };
                    break;
                }
                if offset < end {
                    action = if offset == acc {
                        LeafAction::InsertAt(i)
                    } else {
                        LeafAction::SplitAt(i, offset - acc)
                    };
                    break;
                }
                acc = end;
            }
            match action {
                LeafAction::Extend(i) => {
                    let p = &mut pieces[i];
                    p.len += piece.len;
                    p.newlines = add_nl(p.newlines, piece.newlines);
                }
                LeafAction::InsertAt(i) => pieces.insert(i, piece),
                LeafAction::SplitAt(i, at) => {
                    let (l, r) = pieces[i].split(at, nl);
                    pieces[i] = l;
                    pieces.insert(i + 1, piece);
                    pieces.insert(i + 2, r);
                }
            }
        }
        Node::Internal { children, .. } => {
            let last = children.len() - 1;
            let mut acc = 0;
            let mut ci = last;
            for (i, c) in children.iter().enumerate() {
                let b = c.summary().bytes;
                if offset <= acc + b || i == last {
                    ci = i;
                    break;
                }
                acc += b;
            }
            if let Some(sibling) = insert_rec(&mut children[ci], offset - acc, piece, max, nl) {
                children.insert(ci + 1, sibling);
            }
        }
    }
    n.recompute();
    (n.items() > max).then(|| Arc::new(n.split_off_half(max)))
}

fn delete_rec(
    node: &mut Arc<Node>,
    start: u64,
    end: u64,
    max: usize,
    nl: &mut NewlineFn,
) -> Option<Arc<Node>> {
    let n = Arc::make_mut(node);
    match n {
        Node::Leaf { pieces, .. } => {
            let mut out = Vec::with_capacity(node_capacity(max).max(pieces.len() + 1));
            let mut acc = 0;
            for p in pieces.iter() {
                let (ps, pe) = (acc, acc + p.len);
                acc = pe;
                if pe <= start || ps >= end {
                    out.push(*p);
                    continue;
                }
                if start > ps {
                    out.push(p.split(start - ps, nl).0);
                }
                if end < pe {
                    out.push(p.split(end - ps, nl).1);
                }
            }
            *pieces = out;
        }
        Node::Internal { children, .. } => {
            let mut acc = 0;
            let mut i = 0;
            while i < children.len() {
                let b = children[i].summary().bytes;
                let (cs, ce) = (acc, acc + b);
                acc = ce;
                if ce <= start || cs >= end {
                    i += 1;
                } else if start <= cs && end >= ce {
                    children.remove(i);
                } else {
                    let (s, e) = (start.max(cs) - cs, end.min(ce) - cs);
                    if let Some(sibling) = delete_rec(&mut children[i], s, e, max, nl) {
                        children.insert(i + 1, sibling);
                        i += 1;
                    }
                    i += 1;
                }
            }
            rebalance(children, max);
        }
    }
    n.recompute();
    (n.items() > max).then(|| Arc::new(n.split_off_half(max)))
}

/// Merges underfull children (fewer than max/2 items) with a neighbour, splitting
/// again if the merge overflows.
fn rebalance(children: &mut Vec<Arc<Node>>, max: usize) {
    let min = max / 2;
    let mut i = 0;
    while i < children.len() {
        if children.len() > 1 && children[i].items() < min {
            let a = if i + 1 < children.len() { i } else { i - 1 };
            let b = children.remove(a + 1);
            let b = Arc::try_unwrap(b).unwrap_or_else(|shared| (*shared).clone());
            let left = Arc::make_mut(&mut children[a]);
            left.append(b);
            if left.items() > max {
                let right = left.split_off_half(max);
                children.insert(a + 1, Arc::new(right));
                i = a + 2;
            } else {
                left.recompute();
                i = a;
            }
        } else {
            i += 1;
        }
    }
}

fn visit(n: &Node, start: u64, end: u64, base: u64, f: &mut dyn FnMut(Piece, u64, u64)) {
    let mut acc = base;
    match n {
        Node::Leaf { pieces, .. } => {
            for p in pieces {
                let (ps, pe) = (acc, acc + p.len);
                acc = pe;
                if pe <= start {
                    continue;
                }
                if ps >= end {
                    break;
                }
                let from = start.max(ps) - ps;
                f(*p, from, end.min(pe) - ps - from);
            }
        }
        Node::Internal { children, .. } => {
            for c in children {
                let b = c.summary().bytes;
                let (cs, ce) = (acc, acc + b);
                acc = ce;
                if ce <= start {
                    continue;
                }
                if cs >= end {
                    break;
                }
                visit(c, start, end, cs, f);
            }
        }
    }
}
