//! `flatcap check --fix`: makes the edits that findings carry.

use crate::Finding;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// An edit that settles a finding and leaves what the code does unchanged.
#[derive(Debug, Clone)]
pub struct Fix {
    pub file: PathBuf,
    pub span: Range<usize>,
    /// What the span held when the file was checked.
    pub old: String,
    pub new: String,
}

#[derive(Debug, Default)]
pub struct Applied {
    pub edits: usize,
    pub files: usize,
    /// Files left as they were, with the reason.
    pub failed: Vec<(PathBuf, String)>,
}

/// Makes every edit that does not overlap an earlier one in its file.
pub fn apply(findings: &[Finding]) -> Applied {
    let mut files: BTreeMap<&Path, Vec<&Fix>> = BTreeMap::new();
    for fix in findings.iter().filter_map(|finding| finding.fix.as_ref()) {
        files.entry(&fix.file).or_default().push(fix);
    }
    let edited: Vec<(&Path, Result<usize, String>)> = files
        .into_par_iter()
        .map(|(file, fixes)| (file, edit(file, fixes)))
        .collect();
    let mut applied = Applied::default();
    for (file, result) in edited {
        match result {
            Ok(edits) => {
                applied.edits += edits;
                applied.files += 1;
            }
            Err(reason) => applied.failed.push((file.to_path_buf(), reason)),
        }
    }
    applied
}

fn edit(file: &Path, fixes: Vec<&Fix>) -> Result<usize, String> {
    let text = std::fs::read_to_string(file).map_err(|error| error.to_string())?;
    let (new, edits) = edited(&text, fixes)?;
    if file.extension().is_some_and(|e| e == "rs") && syn::parse_file(&new).is_err() {
        return Err("the edits would leave it with a syntax error".to_string());
    }
    std::fs::write(file, new).map_err(|error| error.to_string())?;
    Ok(edits)
}

fn edited(text: &str, mut fixes: Vec<&Fix>) -> Result<(String, usize), String> {
    fixes.sort_by_key(|fix| (fix.span.start, fix.span.end));
    let mut out = String::with_capacity(text.len() + 16 * fixes.len());
    let mut at = 0;
    let mut edits = 0;
    for fix in fixes {
        if text.get(fix.span.clone()) != Some(&fix.old) {
            return Err("it changed while flatcap was checking it".to_string());
        }
        // The next check finds what is left of an edit inside another.
        if fix.span.start < at {
            continue;
        }
        out.push_str(&text[at..fix.span.start]);
        out.push_str(&fix.new);
        at = fix.span.end;
        edits += 1;
    }
    out.push_str(&text[at..]);
    Ok((out, edits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(span: Range<usize>, old: &str, new: &str) -> Fix {
        Fix {
            file: PathBuf::new(),
            span,
            old: old.to_string(),
            new: new.to_string(),
        }
    }

    #[test]
    fn edits_in_any_order_and_the_first_of_two_that_overlap() {
        let (c, a, inner) = (
            fix(4..5, "c", ""),
            fix(0..1, "a", "xx"),
            fix(2..5, "b c", "?"),
        );
        let result = edited("a b c", vec![&c, &a]);
        assert_eq!(result, Ok(("xx b ".to_string(), 2)));
        assert_eq!(
            edited("a b c", vec![&c, &inner]),
            Ok(("a ?".to_string(), 1))
        );
    }

    #[test]
    fn a_file_that_changed_is_left_alone() {
        assert!(edited("b a", vec![&fix(0..1, "a", "x")]).is_err());
        assert!(edited("", vec![&fix(0..1, "a", "x")]).is_err());
    }
}
