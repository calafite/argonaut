// author: Walter Linhares
// created: 2026-12-06
// modified: 2026-12-19

//! binary lookup and fuzzy ranking for compiler candidates.

use super::Compiler;
use crate::utils::paths::ProjectLayout;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// discovered compiled `.out` binary candidate with its stem and modification time.
struct MatchEntry {
    /// binary file modification timestamp used for newest-target auto-selection.
    mtime: SystemTime,
    /// full path to the `.argo/<stem>.out` binary.
    path: PathBuf,
    /// filename stem of the compiled binary.
    stem: String,
}

/// discovers local compiled binaries and ranks fuzzy stem matches using jaro-winkler distance.
struct FuzzyMatch;

impl FuzzyMatch {
    /// minimum jaro-winkler similarity score required for a candidate to be considered.
    const JARO_THRESHOLD: f64 = 0.65;
    /// minimum top-candidate similarity required to accept a fuzzy match automatically.
    const UPPER_THRESHOLD: f64 = 0.72;
    /// minimum score gap required between the top two candidates to avoid ambiguity errors.
    const DISAMBIGUATION_GAP: f64 = 0.05;

    /// scans `.argo` cache directories in the current directory and immediate subdirectories for `.out` binaries.
    fn find_binaries() -> Result<Vec<MatchEntry>> {
        let current_dir = std::env::current_dir()?;
        let mut entries = Vec::new();

        Self::scan_dir(&current_dir, &mut entries)?;
        if let Ok(read_dir) = fs::read_dir(&current_dir) {
            for item in read_dir.flatten() {
                if item.path().is_dir() && item.file_name() != ".argo" {
                    Self::scan_dir(&item.path(), &mut entries)?;
                }
            }
        }

        Ok(entries)
    }

    /// collects `.out` binary candidates from `dir/.argo` into `entries`.
    fn scan_dir(dir: &Path, entries: &mut Vec<MatchEntry>) -> Result<()> {
        let layout = ProjectLayout::new(dir);
        let argo_dir = layout.cache_dir();

        if !argo_dir.exists() || !argo_dir.is_dir() {
            return Ok(());
        }

        let dir_items = match fs::read_dir(&argo_dir) {
            Ok(items) => items,
            Err(_) => {
                anyhow::bail!("Could not read entries from {}", argo_dir.display());
            }
        };

        for item in dir_items.flatten() {
            let path = item.path();
            if !path.extension().is_some_and(|ext| ext == "out") {
                continue;
            }
            let meta = match item.metadata() {
                Ok(meta) => meta,
                Err(_) => continue,
            };
            let mtime = match meta.modified() {
                Ok(mtime) => mtime,
                Err(_) => continue,
            };
            let stem = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            entries.push(MatchEntry { mtime, path, stem });
        }

        Ok(())
    }

    /// selects the closest candidate to `query_stem`, failing on missing or ambiguous runner-up matches.
    fn match_target(query_stem: &str, candidates: Vec<MatchEntry>) -> Result<(PathBuf, String)> {
        let mut scored = Vec::new();
        let query_lower = query_stem.to_lowercase();

        for entry in candidates {
            let score = strsim::jaro_winkler(&query_lower, &entry.stem.to_lowercase());
            if score >= Self::JARO_THRESHOLD {
                scored.push((score, entry));
            }
        }

        let compare = |first: &(f64, MatchEntry), second: &(f64, MatchEntry)| {
            second
                .0
                .partial_cmp(&first.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        };
        scored.sort_by(compare);

        match scored.as_slice() {
            [(best_score, best_entry), ..] if *best_score >= Self::UPPER_THRESHOLD => {
                if let Some(runner_up) = scored.get(1) {
                    let within = (best_score - runner_up.0).abs() < Self::DISAMBIGUATION_GAP;
                    if within {
                        anyhow::bail!(
                            "Ambiguous target '{query_stem}'. Did you mean '{}' ({:.0}%) or '{}' ({:.0}%)?",
                            best_entry.stem,
                            best_score * 100.0,
                            runner_up.1.stem,
                            runner_up.0 * 100.0,
                        );
                    }
                }

                let label = format!(
                    "{} (jaro-winkler {:.0}%)",
                    best_entry.stem,
                    best_score * 100.0
                );
                Ok((best_entry.path.clone(), label))
            }
            _ => anyhow::bail!("No compiled binary close to '{query_stem}' found."),
        }
    }
}

impl Compiler {
    /// resolves a target query (exact path, stem, fuzzy match, or newest binary) to a binary path and display label.
    pub fn resolve_target(query: Option<&str>) -> Result<(PathBuf, String)> {
        let entries = FuzzyMatch::find_binaries()?;
        if entries.is_empty() {
            anyhow::bail!("No compiled binaries found in local tree. Run 'argo build' first.");
        }

        let query_text = match query {
            Some(text) if !text.trim().is_empty() => text.trim(),
            _ => {
                let best = entries.into_iter().max_by_key(|entry| entry.mtime).unwrap();
                let label = format!("{} (auto-selected newest)", best.stem);
                return Ok((best.path, label));
            }
        };

        let as_path = Path::new(query_text);
        if as_path.exists() {
            let binary = Self::binary_path(as_path);
            if binary.exists() {
                return Ok((binary, query_text.to_string()));
            }
        }

        let clean_stem = query_text
            .strip_suffix(".cpp")
            .or_else(|| query_text.strip_suffix(".s"))
            .or_else(|| query_text.strip_suffix(".asm"))
            .unwrap_or(query_text);

        let exact = entries.iter().find(|entry| entry.stem == clean_stem);
        if let Some(matched) = exact {
            return Ok((matched.path.clone(), matched.stem.clone()));
        }

        FuzzyMatch::match_target(clean_stem, entries)
    }

    /// matches `query_stem` against explicit `(path, stem)` candidates using jaro-winkler similarity.
    pub fn match_candidates(
        query_stem: &str,
        candidates: Vec<(PathBuf, String)>,
    ) -> Result<(PathBuf, String)> {
        let mtime = SystemTime::UNIX_EPOCH;
        let entries = candidates
            .into_iter()
            .map(|(path, stem)| MatchEntry { mtime, path, stem })
            .collect();
        FuzzyMatch::match_target(query_stem, entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// verifies fuzzy matching triggers runner-up ambiguity errors with 2+ close candidates and succeeds for clear winners.
    #[test]
    fn fuzzy_disambiguation() {
        let ambiguous = Compiler::match_candidates(
            "problem_a",
            vec![
                (PathBuf::from("/tmp/problem_1.out"), "problem_1".to_string()),
                (PathBuf::from("/tmp/problem_2.out"), "problem_2".to_string()),
            ],
        );
        let err = ambiguous.expect_err("expected ambiguity error for closely scored candidates");
        assert!(
            err.to_string().contains("Ambiguous target 'problem_a'"),
            "unexpected error: {err}"
        );

        let clear = Compiler::match_candidates(
            "shortest_path",
            vec![
                (
                    PathBuf::from("/tmp/shortest_paths.out"),
                    "shortest_paths".to_string(),
                ),
                (
                    PathBuf::from("/tmp/segment_tree.out"),
                    "segment_tree".to_string(),
                ),
            ],
        )
        .expect("expected clear winner");
        assert_eq!(clear.0, PathBuf::from("/tmp/shortest_paths.out"));
        assert!(clear.1.starts_with("shortest_paths (jaro-winkler"));

        let missing = Compiler::match_candidates(
            "zzzzzzzz",
            vec![(PathBuf::from("/tmp/alpha.out"), "alpha".to_string())],
        );
        assert!(missing.is_err());
    }
}
