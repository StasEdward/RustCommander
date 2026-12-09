//! File compare (Ctrl+Shift+F3): side-by-side rows of a line diff, and byte comparison for
//! the hex mode.

use std::hash::Hash;
use std::time::{Duration, Instant};

/// One row of the side-by-side view: line numbers (0-based) of the left and right file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Same(usize, usize),
    /// Only in the left file (a gap on the right).
    Removed(usize),
    /// Only in the right file.
    Added(usize),
    /// A line replaced by another, shown side by side.
    Changed(usize, usize),
}

impl Row {
    pub fn is_same(self) -> bool {
        matches!(self, Row::Same(..))
    }
}

/// How long the diff may take before it settles for a valid but longer answer.
pub const DIFF_DEADLINE: Duration = Duration::from_secs(2);

/// The rows of a line diff of `a` (left) and `b` (right).
pub fn diff_rows<T: Eq + Hash>(a: &[T], b: &[T], deadline: Duration) -> Vec<Row> {
    use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};
    let ops = capture_diff_slices_deadline(Algorithm::Myers, a, b, Some(Instant::now() + deadline));
    let mut rows = Vec::with_capacity(a.len().max(b.len()));
    // Removed and added lines between two equal runs are shown side by side.
    let (mut old, mut new): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    let flush = |rows: &mut Vec<Row>, old: &mut Vec<usize>, new: &mut Vec<usize>| {
        let pairs = old.len().min(new.len());
        rows.extend((0..pairs).map(|i| Row::Changed(old[i], new[i])));
        rows.extend(old[pairs..].iter().map(|&l| Row::Removed(l)));
        rows.extend(new[pairs..].iter().map(|&r| Row::Added(r)));
        old.clear();
        new.clear();
    };
    for op in ops {
        match op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                flush(&mut rows, &mut old, &mut new);
                rows.extend((0..len).map(|i| Row::Same(old_index + i, new_index + i)));
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => old.extend(old_index..old_index + old_len),
            DiffOp::Insert {
                new_index, new_len, ..
            } => new.extend(new_index..new_index + new_len),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                old.extend(old_index..old_index + old_len);
                new.extend(new_index..new_index + new_len);
            }
        }
    }
    flush(&mut rows, &mut old, &mut new);
    rows
}

/// `diff_rows`, and whether it ran into the deadline (the alignment is then valid but may
/// show more changes than there are).
pub fn diff_rows_checked<T: Eq + Hash>(a: &[T], b: &[T], deadline: Duration) -> (Vec<Row>, bool) {
    let start = Instant::now();
    let rows = diff_rows(a, b, deadline);
    let approximate = start.elapsed() >= deadline;
    (rows, approximate)
}

/// The comparison was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

fn block_starts(rows: &[Row]) -> impl DoubleEndedIterator<Item = usize> + '_ {
    (0..rows.len()).filter(|&i| !rows[i].is_same() && (i == 0 || rows[i - 1].is_same()))
}

/// The first row of the next (or previous) block of differences from `from`; None when
/// there is none that way.
pub fn next_block(rows: &[Row], from: usize, forward: bool) -> Option<usize> {
    if forward {
        block_starts(rows).find(|&i| i > from)
    } else {
        block_starts(rows).rev().find(|&i| i < from)
    }
}

/// Blocks of differences (consecutive rows that are not `Same` count once).
pub fn count_blocks(rows: &[Row]) -> usize {
    block_starts(rows).count()
}

/// The first row of every block of differences, in order. Made once (with the diff), it lets
/// `next_block_in` find the next block without walking the rows.
pub fn block_list(rows: &[Row]) -> Vec<usize> {
    block_starts(rows).collect()
}

/// `next_block` over a `block_list`.
pub fn next_block_in(blocks: &[usize], from: usize, forward: bool) -> Option<usize> {
    if forward {
        blocks.get(blocks.partition_point(|&b| b <= from)).copied()
    } else {
        let i = blocks.partition_point(|&b| b < from);
        i.checked_sub(1).map(|i| blocks[i])
    }
}

/// Where a bounded search for a differing byte stopped (`diff_step`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The first differing byte (searching forward) or the last one (backward).
    Found(usize),
    /// There is no differing byte that way.
    Nothing,
    /// None up to this offset; the search goes on from here.
    Continue(usize),
}

/// Looks for a differing byte at most `budget` bytes from `pos`: forward from `pos`, or
/// backward before it. A byte past the end of one file differs when the other has it.
/// Called again with the offset of `Continue`, it searches the whole file in bounded steps.
pub fn diff_step(a: &[u8], b: &[u8], pos: usize, forward: bool, budget: usize) -> Step {
    const BLOCK: usize = 64 * 1024;
    let budget = budget.max(1);
    let len = a.len().max(b.len());
    let common = a.len().min(b.len());
    if forward {
        if pos >= len {
            return Step::Nothing;
        }
        let end = pos.saturating_add(budget).min(len);
        let stop = end.min(common);
        if pos < stop
            && let Some(off) = first_difference(&a[pos..stop], &b[pos..stop])
        {
            return Step::Found(pos + off);
        }
        if end > common {
            return Step::Found(pos.max(common));
        }
        if end >= len {
            Step::Nothing
        } else {
            Step::Continue(end)
        }
    } else {
        let pos = pos.min(len);
        if pos == 0 {
            return Step::Nothing;
        }
        if pos > common {
            return Step::Found(pos - 1);
        }
        let start = pos.saturating_sub(budget);
        let mut end = pos;
        while end > start {
            let from = end.saturating_sub(BLOCK).max(start);
            if a[from..end] != b[from..end] {
                return (from..end)
                    .rev()
                    .find(|&i| a[i] != b[i])
                    .map_or(Step::Nothing, Step::Found);
            }
            end = from;
        }
        if start == 0 {
            Step::Nothing
        } else {
            Step::Continue(start)
        }
    }
}

/// The bytes of row `row` (`width` bytes per row) differ between `a` and `b` (a row past the
/// end of one file differs when the other has bytes there).
pub fn hex_row_differs(a: &[u8], b: &[u8], row: usize, width: usize) -> bool {
    fn part(x: &[u8], row: usize, width: usize) -> &[u8] {
        let start = (row * width).min(x.len());
        &x[start..(start + width).min(x.len())]
    }
    part(a, row, width) != part(b, row, width)
}

fn rows_of(a: &[u8], b: &[u8], width: usize) -> usize {
    a.len().max(b.len()).div_ceil(width)
}

/// The next (or previous) row after `from` whose bytes differ.
pub fn next_hex_row(a: &[u8], b: &[u8], from: usize, forward: bool, width: usize) -> Option<usize> {
    if forward {
        let start = (from + 1) * width;
        if start >= a.len().max(b.len()) {
            return None;
        }
        let (ta, tb) = (&a[start.min(a.len())..], &b[start.min(b.len())..]);
        first_difference(ta, tb).map(|off| (start + off) / width)
    } else {
        (0..from.min(rows_of(a, b, width)))
            .rev()
            .find(|&r| hex_row_differs(a, b, r, width))
    }
}

/// Offset of the first differing byte (the shorter length when one is a prefix of the
/// other); None when the files are identical.
pub fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    first_difference_until(a, b, &std::sync::atomic::AtomicBool::new(false)).unwrap_or(None)
}

/// `first_difference` that stops when `cancel` is set (checked every 64 KiB).
pub fn first_difference_until(
    a: &[u8],
    b: &[u8],
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Option<usize>, Cancelled> {
    const BLOCK: usize = 64 * 1024;
    let common = a.len().min(b.len());
    let mut at = 0;
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Cancelled);
        }
        if at >= common {
            break;
        }
        let end = (at + BLOCK).min(common);
        if a[at..end] != b[at..end] {
            return Ok((at..end).find(|&i| a[i] != b[i]));
        }
        at = end;
    }
    Ok((a.len() != b.len()).then_some(common))
}

/// Splits UTF-16 text into lines (`\n`, with a `\r` before it dropped).
pub fn split_lines(text: &[u16]) -> Vec<&[u16]> {
    const LF: u16 = 0x0A;
    const CR: u16 = 0x0D;
    let mut lines: Vec<&[u16]> = text
        .split(|&c| c == LF)
        .map(|l| l.strip_suffix(&[CR]).unwrap_or(l))
        .collect();
    // A newline at the end closes the last line rather than starting an empty one.
    if text.is_empty() || text.last() == Some(&LF) {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(a: &[&str], b: &[&str]) -> Vec<Row> {
        diff_rows(a, b, DIFF_DEADLINE)
    }

    #[test]
    fn identical() {
        let r = rows(&["a", "b"], &["a", "b"]);
        assert_eq!(r, [Row::Same(0, 0), Row::Same(1, 1)]);
        assert_eq!(count_blocks(&r), 0);
        assert_eq!(next_block(&r, 0, true), None);
    }

    #[test]
    fn insert_delete_change() {
        // a: x  keep1  old  keep2  gone
        // b:    keep1  new  keep2        added
        let r = rows(
            &["x", "keep1", "old", "keep2", "gone"],
            &["keep1", "new", "keep2", "added"],
        );
        assert_eq!(
            r,
            [
                Row::Removed(0),
                Row::Same(1, 0),
                Row::Changed(2, 1),
                Row::Same(3, 2),
                Row::Changed(4, 3),
            ]
        );
        assert_eq!(count_blocks(&r), 3);
        assert_eq!(next_block(&r, 0, true), Some(2));
        assert_eq!(next_block(&r, 2, true), Some(4));
        assert_eq!(next_block(&r, 4, true), None);
        assert_eq!(next_block(&r, 4, false), Some(2));
        assert_eq!(next_block(&r, 2, false), Some(0));
        assert_eq!(next_block(&r, 0, false), None);
    }

    #[test]
    fn uneven_replacement_pairs_then_gaps() {
        let r = rows(&["k", "a1", "a2", "a3", "k2"], &["k", "b1", "k2"]);
        assert_eq!(
            r,
            [
                Row::Same(0, 0),
                Row::Changed(1, 1),
                Row::Removed(2),
                Row::Removed(3),
                Row::Same(4, 2),
            ]
        );
        assert_eq!(count_blocks(&r), 1);
    }

    #[test]
    fn deadline_still_gives_a_valid_alignment() {
        let a: Vec<u32> = (0..3000).collect();
        let b: Vec<u32> = (0..3000).rev().collect();
        let r = diff_rows(&a, &b, Duration::ZERO);
        // Every line of both files appears once, in order.
        let left: Vec<usize> = r
            .iter()
            .filter_map(|x| match *x {
                Row::Same(l, _) | Row::Removed(l) | Row::Changed(l, _) => Some(l),
                Row::Added(_) => None,
            })
            .collect();
        let right: Vec<usize> = r
            .iter()
            .filter_map(|x| match *x {
                Row::Same(_, r) | Row::Added(r) | Row::Changed(_, r) => Some(r),
                Row::Removed(_) => None,
            })
            .collect();
        assert_eq!(left, (0..3000).collect::<Vec<_>>());
        assert_eq!(right, (0..3000).collect::<Vec<_>>());
    }

    #[test]
    fn tells_when_the_diff_was_cut_short() {
        let (_, approximate) = diff_rows_checked(&["a", "b"], &["a", "b"], DIFF_DEADLINE);
        assert!(!approximate);
        let a: Vec<u32> = (0..3000).collect();
        let b: Vec<u32> = (0..3000).rev().collect();
        let (_, approximate) = diff_rows_checked(&a, &b, Duration::ZERO);
        assert!(approximate);
    }

    #[test]
    fn first_difference_can_be_cancelled() {
        use std::sync::atomic::AtomicBool;
        assert_eq!(
            first_difference_until(b"ab", b"ax", &AtomicBool::new(false)),
            Ok(Some(1))
        );
        assert_eq!(
            first_difference_until(b"ab", b"ab", &AtomicBool::new(false)),
            Ok(None)
        );
        assert_eq!(
            first_difference_until(b"ab", b"ax", &AtomicBool::new(true)),
            Err(Cancelled)
        );
    }

    #[test]
    fn hex_rows() {
        let a = b"0123456789abcdefSAME-SAME-SAME!!xyz";
        let b = b"0123456789abcdeFSAME-SAME-SAME!!xy";
        assert!(hex_row_differs(a, b, 0, 16));
        assert!(!hex_row_differs(a, b, 1, 16));
        assert!(hex_row_differs(a, b, 2, 16), "shorter right file");
        assert!(!hex_row_differs(a, b, 3, 16), "past both ends");
        assert_eq!(next_hex_row(a, b, 0, true, 16), Some(2));
        assert_eq!(next_hex_row(a, b, 2, true, 16), None);
        assert_eq!(next_hex_row(a, b, 2, false, 16), Some(0));
        assert_eq!(first_difference(a, b), Some(15));
        assert_eq!(first_difference(b"abc", b"abcd"), Some(3));
        assert_eq!(first_difference(b"abc", b"abc"), None);
    }

    #[test]
    fn block_lists_find_blocks_like_the_rows() {
        let r = rows(
            &["x", "keep1", "old", "keep2", "gone"],
            &["keep1", "new", "keep2", "added"],
        );
        let blocks = block_list(&r);
        assert_eq!(blocks, [0, 2, 4]);
        for from in 0..=r.len() {
            for forward in [true, false] {
                assert_eq!(
                    next_block_in(&blocks, from, forward),
                    next_block(&r, from, forward),
                    "from {from}, forward {forward}"
                );
            }
        }
        assert!(block_list(&rows(&["a"], &["a"])).is_empty());
    }

    /// Runs `diff_step` to the end, counting the steps.
    fn search(a: &[u8], b: &[u8], mut pos: usize, forward: bool, budget: usize) -> (Step, usize) {
        let mut steps = 0;
        loop {
            steps += 1;
            match diff_step(a, b, pos, forward, budget) {
                Step::Continue(p) => {
                    assert!(
                        if forward { p > pos } else { p < pos },
                        "each step makes progress"
                    );
                    pos = p;
                }
                done => return (done, steps),
            }
        }
    }

    #[test]
    fn diff_steps_find_the_next_difference_within_a_budget() {
        let mut a = vec![0u8; 1000];
        let mut b = a.clone();
        b[10] = 1;
        b[700] = 1;
        assert_eq!(diff_step(&a, &b, 0, true, 5), Step::Continue(5));
        assert_eq!(diff_step(&a, &b, 5, true, 100), Step::Found(10));
        assert_eq!(search(&a, &b, 11, true, 64), (Step::Found(700), 11));
        assert_eq!(search(&a, &b, 701, true, 64).0, Step::Nothing);
        assert_eq!(search(&a, &b, 700, false, 64).0, Step::Found(10));
        assert_eq!(search(&a, &b, 1000, false, 64).0, Step::Found(700));
        assert_eq!(search(&a, &b, 10, false, 3).0, Step::Nothing);
        assert_eq!(diff_step(&a, &b, 0, false, 64), Step::Nothing);
        // A longer file: its extra bytes differ.
        a.extend_from_slice(b"tail");
        assert_eq!(search(&a, &b, 701, true, 64).0, Step::Found(1000));
        assert_eq!(diff_step(&a, &b, 1004, false, 1), Step::Found(1003));
        assert_eq!(diff_step(&a, &b, 1004, true, 64), Step::Nothing);
        assert_eq!(search(&a, &b, 1000, false, 64).0, Step::Found(700));
    }

    #[test]
    fn diff_steps_agree_with_the_hex_rows() {
        let a = b"0123456789abcdefSAME-SAME-SAME!!xyz";
        let b = b"0123456789abcdeFSAME-SAME-SAME!!xy";
        for from in 0..4 {
            for forward in [true, false] {
                let pos = if forward { (from + 1) * 16 } else { from * 16 };
                let row = match search(a, b, pos, forward, 3).0 {
                    Step::Found(off) => Some(off / 16),
                    _ => None,
                };
                assert_eq!(
                    row,
                    next_hex_row(a, b, from, forward, 16),
                    "{from} {forward}"
                );
            }
        }
    }

    #[test]
    fn lines() {
        let t: Vec<u16> = "a\r\nb\n\nc".encode_utf16().collect();
        let l: Vec<String> = split_lines(&t)
            .iter()
            .map(|x| String::from_utf16_lossy(x))
            .collect();
        assert_eq!(l, ["a", "b", "", "c"]);
        let t: Vec<u16> = "x\n".encode_utf16().collect();
        assert_eq!(
            split_lines(&t).len(),
            1,
            "a final newline ends the last line"
        );
        assert!(split_lines(&[]).is_empty());
    }
}
