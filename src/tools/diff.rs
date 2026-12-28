//! Compares two texts line by line, and changed lines word by word.

use std::ops::Range;
use std::time::{Duration, Instant};

use similar::{Algorithm, DiffOp, capture_diff_slices_deadline};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Rules {
    pub ignore_space: bool,
    pub ignore_case: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Row {
    Same(usize, usize),
    /// A line on the left that became one on the right.
    Changed(usize, usize),
    Removed(usize),
    Added(usize),
    /// Lines that are the same and not shown.
    Folded(usize),
}

pub struct Diff {
    pub left: Vec<String>,
    pub right: Vec<String>,
    ops: Vec<DiffOp>,
    /// Whether the last lines end in a new line.
    ends: (bool, bool),
    pub removed: usize,
    pub added: usize,
}

fn key(line: &str, rules: Rules) -> String {
    let line = if rules.ignore_space { line.split_whitespace().collect::<String>() } else { line.to_string() };
    if rules.ignore_case { line.to_lowercase() } else { line }
}

impl Diff {
    pub fn new(left: &str, right: &str, rules: Rules) -> Self {
        let split = |text: &str| text.lines_with_returns();
        let (left_lines, right_lines) = (split(left), split(right));
        let ends = (left.ends_with('\n'), right.ends_with('\n'));
        let keys = |lines: &[String]| lines.iter().map(|line| key(line, rules)).collect::<Vec<_>>();
        let (a, b) = (keys(&left_lines), keys(&right_lines));
        // Past the deadline the result is still right, only less tidy.
        let found = capture_diff_slices_deadline(Algorithm::Myers, &a, &b, Some(Instant::now() + Duration::from_secs(4)));
        let mut ops = Vec::with_capacity(found.len() + 1);
        for op in found {
            // A last line without a new line isn't the same as one with it, unless only the words matter.
            let open = (op.old_range().end == left_lines.len() && !ends.0, op.new_range().end == right_lines.len() && !ends.1);
            match op {
                DiffOp::Equal { old_index, new_index, len } if open.0 != open.1 && !rules.ignore_space => {
                    if len > 1 {
                        ops.push(DiffOp::Equal { old_index, new_index, len: len - 1 });
                    }
                    ops.push(DiffOp::Replace { old_index: old_index + len - 1, old_len: 1, new_index: new_index + len - 1, new_len: 1 });
                }
                op => ops.push(op),
            }
        }
        let removed = ops.iter().filter(|op| !matches!(op, DiffOp::Equal { .. })).map(|op| op.old_range().len()).sum();
        let added = ops.iter().filter(|op| !matches!(op, DiffOp::Equal { .. })).map(|op| op.new_range().len()).sum();
        Self { left: left_lines, right: right_lines, ops, ends, removed, added }
    }

    /// Whether nothing differs that the rules care about.
    pub fn same(&self) -> bool {
        self.removed + self.added == 0
    }

    /// Says what differs between two changed lines that look the same.
    pub fn unseen(&self, l: usize, r: usize) -> Option<&'static str> {
        let (a, b) = (&self.left[l], &self.right[r]);
        if a != b {
            return (a.trim_end_matches('\r') == b.trim_end_matches('\r')).then(|| if a.ends_with('\r') { "Windows line ending on the left" } else { "Windows line ending on the right" });
        }
        Some(if self.ends.0 { "No new line at the end on the right" } else { "No new line at the end on the left" })
    }

    /// The rows to show. `context` folds unchanged stretches down to that many lines around changes.
    pub fn rows(&self, context: Option<usize>) -> Vec<Row> {
        let mut rows = Vec::new();
        let last = self.ops.len().saturating_sub(1);
        for (n, op) in self.ops.iter().enumerate() {
            let (old, new) = (op.old_range(), op.new_range());
            match op {
                DiffOp::Equal { len, .. } => {
                    let (head, tail) = match context {
                        Some(lines) => (if n == 0 { 0 } else { lines }, if n == last { 0 } else { lines }),
                        None => (*len, 0),
                    };
                    let same = |i: usize| Row::Same(old.start + i, new.start + i);
                    // Folding a single line would take as much room as showing it.
                    if head + tail + 1 >= *len {
                        rows.extend((0..*len).map(same));
                    } else {
                        rows.extend((0..head).map(same));
                        rows.push(Row::Folded(len - head - tail));
                        rows.extend((len - tail..*len).map(same));
                    }
                }
                _ => {
                    let both = old.len().min(new.len());
                    rows.extend((0..both).map(|i| Row::Changed(old.start + i, new.start + i)));
                    rows.extend((old.start + both..old.end).map(Row::Removed));
                    rows.extend((new.start + both..new.end).map(Row::Added));
                }
            }
        }
        rows
    }

    /// A patch that `patch` and `git apply` read. With rules, unchanged lines are shown as they are on the left.
    pub fn patch(&self, left_name: &str, right_name: &str) -> String {
        let mut out = String::new();
        for group in similar::group_diff_ops(self.ops.clone(), 3) {
            let (Some(first), Some(last)) = (group.first(), group.last()) else { continue };
            if group.iter().all(|op| matches!(op, DiffOp::Equal { .. })) {
                continue;
            }
            let range = |range: Range<usize>| match range.len() {
                // An empty side names the line before it.
                0 => format!("{},0", range.start),
                1 => format!("{}", range.start + 1),
                len => format!("{},{len}", range.start + 1),
            };
            out += &format!("@@ -{} +{} @@\n", range(first.old_range().start..last.old_range().end), range(first.new_range().start..last.new_range().end));
            for op in &group {
                let mut push = |sign: char, lines: &[String], range: Range<usize>, ends: bool| {
                    for i in range {
                        out.push(sign);
                        out += &lines[i];
                        out.push('\n');
                        if i + 1 == lines.len() && !ends {
                            out += "\\ No newline at end of file\n";
                        }
                    }
                };
                match op {
                    DiffOp::Equal { .. } => push(' ', &self.left, op.old_range(), self.ends.0),
                    _ => {
                        push('-', &self.left, op.old_range(), self.ends.0);
                        push('+', &self.right, op.new_range(), self.ends.1);
                    }
                }
            }
        }
        if out.is_empty() { out } else { format!("--- {left_name}\n+++ {right_name}\n{out}") }
    }
}

trait Lines {
    fn lines_with_returns(&self) -> Vec<String>;
}

impl Lines for str {
    /// Lines without their new line, but with a carriage return if they have one, so patches stay exact.
    fn lines_with_returns(&self) -> Vec<String> {
        let mut lines: Vec<String> = self.split('\n').map(str::to_string).collect();
        if lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines
    }
}

/// The parts that differ between two lines, by word.
pub fn words(left: &str, right: &str, rules: Rules) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    // Words are no help in very long lines, such as minified code.
    if left.len() + right.len() > 20_000 {
        return (Vec::new(), Vec::new());
    }
    let split = |text: &str| -> Vec<(Range<usize>, String)> {
        text.split_word_bound_indices().filter(|(_, word)| !rules.ignore_space || !word.trim().is_empty()).map(|(at, word)| (at..at + word.len(), if rules.ignore_case { word.to_lowercase() } else { word.to_string() })).collect()
    };
    let (a, b) = (split(left), split(right));
    let keys = |words: &[(Range<usize>, String)]| words.iter().map(|(_, word)| word.clone()).collect::<Vec<_>>();
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &keys(&a), &keys(&b), Some(Instant::now() + Duration::from_millis(20)));
    let (mut old, mut new) = (Vec::new(), Vec::new());
    let add = |found: &mut Vec<Range<usize>>, words: &[(Range<usize>, String)], range: Range<usize>| {
        if let (Some(first), Some(last)) = (words.get(range.start), range.end.checked_sub(1).and_then(|end| words.get(end)))
            && !range.is_empty()
        {
            found.push(first.0.start..last.0.end);
        }
    };
    for op in ops.iter().filter(|op| !matches!(op, DiffOp::Equal { .. })) {
        add(&mut old, &a, op.old_range());
        add(&mut new, &b, op.new_range());
    }
    (old, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The patch has to turn one file into the other, also without a last new line and with Windows line ends.
    #[test]
    fn patches_apply() {
        let long: String = (0..60).map(|n| format!("line {n}\n")).collect();
        let cases = [
            ("a\nb\nc\n", "a\nB\nc\nd"),
            ("a\nb", "a\nb\n"),
            ("a\nb", "a\nb\nc\n"),
            ("a\nb\n", "b"),
            ("", "new\n"),
            ("x\r\ny\r\n", "x\r\nz\r\n"),
            (&long, &long.replace("line 5\n", "").replace("line 40\n", "line 40\nmore\n")),
        ];
        for (left, right) in cases {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("f"), left).unwrap();
            std::fs::write(dir.path().join("p"), Diff::new(left, right, Rules::default()).patch("f", "f")).unwrap();
            let done = std::process::Command::new("patch").current_dir(dir.path()).args(["--binary", "-s", "f", "p"]).status();
            let Ok(done) = done else { return };
            assert!(done.success(), "{left:?}");
            assert_eq!(std::fs::read_to_string(dir.path().join("f")).unwrap_or_default(), right);
        }
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)] // One changed word is one range.
    fn rules_and_folds() {
        let rules = Rules { ignore_space: true, ignore_case: true };
        assert!(Diff::new("Hello  World\n", "helloworld", rules).same());
        let diff = Diff::new("1\n2\n3\n4\n5\n6\n7\n", "1\n2\n3\n4\n5\n6\nx\n", Rules::default());
        assert_eq!(diff.rows(Some(2)), [Row::Folded(4), Row::Same(4, 4), Row::Same(5, 5), Row::Changed(6, 6)]);
        assert_eq!(words("the red car", "the blue car", rules), (vec![4..7], vec![4..8]));
    }
}
