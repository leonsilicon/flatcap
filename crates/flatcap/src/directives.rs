//! Suppression comments, which Oxlint (and ESLint) apply to every rule, plugin rules included:
//! `oxlint-disable`/`oxlint-enable` blocks, `oxlint-disable-line` and `oxlint-disable-next-line`,
//! plus the same with the `eslint-` prefix. Findings that one of them covers are dropped.

use oxc_ast::ast::Comment;

#[derive(Debug, Default)]
pub struct Suppressions {
    /// `(rule or None for all rules, start offset, end offset)`, half-open over a finding's start.
    ranges: Vec<(Option<String>, u32, u32)>,
}

fn line_starts(text: &str) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index as u32 + 1);
        }
    }
    starts
}

fn line_of(starts: &[u32], offset: u32) -> usize {
    starts.partition_point(|&s| s <= offset) - 1
}

impl Suppressions {
    pub fn collect(text: &str, comments: &[Comment]) -> Suppressions {
        let mut out = Suppressions::default();
        let mut starts: Option<Vec<u32>> = None;
        // Open `disable` blocks: (rule, start). `enable` closes the matching one, or every one.
        let mut open: Vec<(Option<String>, u32)> = Vec::new();
        let len = text.len() as u32;
        for comment in comments {
            let raw = &text[comment.span.start as usize..comment.span.end as usize];
            let body = if let Some(rest) = raw.strip_prefix("//") {
                rest
            } else {
                raw.strip_prefix("/*")
                    .and_then(|r| r.strip_suffix("*/"))
                    .unwrap_or(raw)
            };
            let body = body.trim();
            let Some((directive, rest)) = ["oxlint-", "eslint-"].iter().find_map(|prefix| {
                let tail = body.strip_prefix(prefix)?;
                let end = tail.find(|c: char| c.is_whitespace()).unwrap_or(tail.len());
                Some((&tail[..end], &tail[end..]))
            }) else {
                continue;
            };
            if !matches!(
                directive,
                "disable" | "enable" | "disable-line" | "disable-next-line"
            ) {
                continue;
            }
            // Rules are comma-separated; `--` starts a free-form description.
            let list = rest.split("--").next().unwrap_or("");
            let rules: Vec<Option<String>> = {
                let named: Vec<String> = list
                    .split(',')
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_owned)
                    .collect();
                if named.is_empty() {
                    vec![None]
                } else {
                    named.into_iter().map(Some).collect()
                }
            };
            let starts = starts.get_or_insert_with(|| line_starts(text));
            match directive {
                "disable-line" => {
                    let line = line_of(starts, comment.span.start);
                    let from = starts[line];
                    let to = starts.get(line + 1).copied().unwrap_or(len + 1);
                    for rule in rules {
                        out.ranges.push((rule, from, to));
                    }
                }
                "disable-next-line" => {
                    let line = line_of(
                        starts,
                        comment.span.end.saturating_sub(1).max(comment.span.start),
                    );
                    let from = starts.get(line + 1).copied().unwrap_or(len + 1);
                    let to = starts.get(line + 2).copied().unwrap_or(len + 1);
                    for rule in rules {
                        out.ranges.push((rule, from, to));
                    }
                }
                "disable" => {
                    for rule in rules {
                        open.push((rule, comment.span.end));
                    }
                }
                _ => {
                    for rule in rules {
                        let mut index = 0;
                        while index < open.len() {
                            if rule.is_none() || open[index].0 == rule {
                                let (r, from) = open.remove(index);
                                out.ranges.push((r, from, comment.span.start));
                            } else {
                                index += 1;
                            }
                        }
                    }
                }
            }
        }
        for (rule, from) in open {
            out.ranges.push((rule, from, len + 1));
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn covers(&self, rule: &str, offset: u32) -> bool {
        self.ranges.iter().any(|(r, from, to)| {
            (r.is_none() || r.as_deref() == Some(rule)) && *from <= offset && offset < *to
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::facts;
    use std::path::Path;

    fn covered(source: &str, rule: &str, needle: &str) -> bool {
        let allocator = oxc_allocator::Allocator::default();
        let facts = facts::parse(&allocator, Path::new("a.ts"), source).unwrap();
        facts
            .suppressions
            .covers(rule, source.find(needle).unwrap() as u32)
    }

    #[test]
    fn next_line_covers_only_the_next_line_and_named_rules() {
        let source =
            "// oxlint-disable-next-line flatcap/a, flatcap/b -- why\nconst x = 1;\nconst y = 2;\n";
        assert!(covered(source, "flatcap/a", "const x"));
        assert!(covered(source, "flatcap/b", "const x"));
        assert!(!covered(source, "flatcap/c", "const x"));
        assert!(!covered(source, "flatcap/a", "const y"));
    }

    #[test]
    fn line_comments_cover_their_own_line() {
        let source = "const x = 1; // eslint-disable-line\nconst y = 2;\n";
        assert!(covered(source, "flatcap/anything", "const x"));
        assert!(!covered(source, "flatcap/anything", "const y"));
    }

    #[test]
    fn blocks_run_until_enable_or_the_end_of_the_file() {
        let source =
            "a();\n/* oxlint-disable flatcap/a */\nb();\n/* oxlint-enable flatcap/a */\nc();\n";
        assert!(!covered(source, "flatcap/a", "a()"));
        assert!(covered(source, "flatcap/a", "b()"));
        assert!(!covered(source, "flatcap/a", "c()"));
        assert!(covered("/* eslint-disable */\nz();\n", "flatcap/a", "z()"));
    }

    #[test]
    fn other_comments_are_not_directives() {
        assert!(!covered("// oxlint-disabled\nx();\n", "flatcap/a", "x()"));
        assert!(!covered(
            "// note: oxlint-disable-next-line\nx();\n",
            "flatcap/a",
            "x()"
        ));
    }
}
