//! Flatcap's architecture checks in one parallel pass over a workspace.

pub mod crates;
pub mod directives;
pub mod facts;
pub mod generated;
pub mod graph;
pub mod json;
pub mod layout;
pub mod manifest;
pub mod modules;
pub mod paths;
pub mod resolve;
mod resolve_cargo;
mod resolve_cfg;
mod resolve_facts;
pub mod rules;
pub mod rust;
pub mod settings;
pub mod workspace;

use rayon::prelude::*;
use serde::Serialize;
use std::path::{Path, PathBuf};
use workspace::{Context, Env};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub file: String,
    pub rule_id: String,
    pub message_id: String,
    pub message: String,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    /// Byte offsets into the file, which is what Oxlint reports.
    pub start: u32,
    pub end: u32,
}

/// Line and UTF-16 column (both 1-based) of a byte offset, as ESLint reports them.
pub(crate) struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub(crate) fn new(text: &str) -> Self {
        let mut starts = vec![0];
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => starts.push(i + 1),
                b'\r' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    starts.push(i + 1);
                }
                0xE2 if bytes.get(i + 1) == Some(&0x80)
                    && matches!(bytes.get(i + 2), Some(0xA8) | Some(0xA9)) =>
                {
                    starts.push(i + 3);
                    i += 2;
                }
                _ => {}
            }
            i += 1;
        }
        LineIndex { starts }
    }

    pub(crate) fn position(&self, text: &str, offset: usize) -> (usize, usize) {
        let offset = offset.min(text.len());
        let line = self.starts.partition_point(|&s| s <= offset) - 1;
        let column = text[self.starts[line]..offset].encode_utf16().count() + 1;
        (line + 1, column)
    }
}

pub const CODE_EXTENSIONS: [&str; 8] = ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"];

/// Checks `files` (absolute paths) and returns every finding, sorted by file and position. Each
/// directory in `workspaces` is also checked as a whole (its manifests and the files outside packages),
/// whether or not it holds a code file of its own. A finding about a manifest or another file of the
/// workspace is reported once, at that file, however many checked files led to it.
pub fn check_files(
    settings: settings::Settings,
    cwd: PathBuf,
    files: &[PathBuf],
    workspaces: &[PathBuf],
) -> Vec<Finding> {
    let ctx = Context::new(settings, cwd);
    // A source-less file directly in the directory stands for it: the rules run their workspace-wide
    // checks for a file at the workspace root.
    let probes: Vec<PathBuf> = workspaces
        .iter()
        .map(|dir| dir.join("flatcap.workspace.js"))
        .collect();
    let mut findings: Vec<Finding> = files
        .par_iter()
        .map(|file| (file, None))
        .chain(probes.par_iter().map(|probe| (probe, Some(""))))
        .flat_map_iter(|(file, text)| check_file(&ctx, file, text))
        .collect();
    findings.sort_by(|a, b| {
        (&a.file, a.start, &a.rule_id, &a.message).cmp(&(&b.file, b.start, &b.rule_id, &b.message))
    });
    findings.dedup_by(|a, b| {
        (&a.file, a.start, &a.rule_id, &a.message) == (&b.file, b.start, &b.rule_id, &b.message)
    });
    findings
}

/// Checks one file, read from disk unless its `text` is given.
fn check_file(ctx: &Context, file: &Path, text: Option<&str>) -> Vec<Finding> {
    let read;
    let text = match text {
        Some(text) => text,
        None => {
            let Ok(bytes) = std::fs::read(file) else {
                return Vec::new();
            };
            let Ok(text) = String::from_utf8(bytes) else {
                return Vec::new();
            };
            read = text;
            read.strip_prefix('\u{feff}').unwrap_or(&read)
        }
    };
    let Some(facts) = facts::parse(file, text) else {
        eprintln!("flatcap: skipped {} (does not parse)", file.display());
        return Vec::new();
    };
    let env = Env::new(ctx, file, text);
    let mut diagnostics = rules::check_file(&env, &facts);
    if !facts.suppressions.is_empty() {
        diagnostics.retain(|d| {
            // A finding about another file is not this file's to suppress.
            d.subject.is_some()
                || !facts
                    .suppressions
                    .covers(&format!("flatcap/{}", d.rule), d.start)
        });
    }
    if diagnostics.is_empty() {
        return Vec::new();
    }
    let index = LineIndex::new(text);
    diagnostics
        .into_iter()
        .map(|d| {
            if let Some(subject) = &d.subject {
                return Finding {
                    file: paths::display(&env.root.join(subject)),
                    rule_id: format!("flatcap/{}", d.rule),
                    message_id: d.message_id.to_string(),
                    message: d.message,
                    line: 1,
                    column: 1,
                    end_line: 1,
                    end_column: 1,
                    start: 0,
                    end: 0,
                };
            }
            let (line, column) = index.position(text, d.start as usize);
            let (end_line, end_column) = index.position(text, d.end as usize);
            Finding {
                file: paths::display(file),
                rule_id: format!("flatcap/{}", d.rule),
                message_id: d.message_id.to_string(),
                message: d.message,
                line,
                column,
                end_line,
                end_column,
                start: d.start,
                end: d.end,
            }
        })
        .collect()
}
