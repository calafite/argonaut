// author: Walter Linhares
// created: 2026-12-20
// modified: 2026-12-20
//! per-file system include provenance tracking, pruning, and `<bits/stdc++.h>` deduplication.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// umbrella GNU standard library header that transitively includes standard C++ headers.
const BITS_HEADER: &str = "<bits/stdc++.h>";

/// standard C++ and C-compatibility headers covered by `<bits/stdc++.h>`.
const STD_HEADERS: &[&str] = &[
    "algorithm",
    "any",
    "array",
    "atomic",
    "barrier",
    "bit",
    "bitset",
    "cassert",
    "cctype",
    "cerrno",
    "cfenv",
    "cfloat",
    "charconv",
    "chrono",
    "cinttypes",
    "climits",
    "clocale",
    "cmath",
    "codecvt",
    "compare",
    "complex",
    "concepts",
    "condition_variable",
    "coroutine",
    "csetjmp",
    "csignal",
    "cstdarg",
    "cstddef",
    "cstdint",
    "cstdio",
    "cstdlib",
    "cstring",
    "ctime",
    "cuchar",
    "cwchar",
    "cwctype",
    "deque",
    "exception",
    "expected",
    "filesystem",
    "flat_map",
    "flat_set",
    "format",
    "forward_list",
    "fstream",
    "functional",
    "future",
    "initializer_list",
    "iomanip",
    "ios",
    "iosfwd",
    "iostream",
    "istream",
    "iterator",
    "latch",
    "limits",
    "list",
    "locale",
    "map",
    "mdspan",
    "memory",
    "memory_resource",
    "mutex",
    "new",
    "numbers",
    "numeric",
    "optional",
    "ostream",
    "print",
    "queue",
    "random",
    "ranges",
    "ratio",
    "regex",
    "scoped_allocator",
    "semaphore",
    "set",
    "shared_mutex",
    "source_location",
    "span",
    "sstream",
    "stack",
    "stacktrace",
    "stdexcept",
    "stdfloat",
    "stop_token",
    "streambuf",
    "string",
    "string_view",
    "syncstream",
    "system_error",
    "thread",
    "tuple",
    "type_traits",
    "typeindex",
    "typeinfo",
    "unordered_map",
    "unordered_set",
    "utility",
    "valarray",
    "variant",
    "vector",
];

/// recorded system or unresolved `#include` directive tagged with its declaring source file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IncludeEntry {
    /// formatted include target such as `<vector>` or `"custom.hpp"`.
    pub header: String,

    /// canonical path of the file that contained this include directive.
    pub source_file: PathBuf,

    /// whether this include appeared inside a conditional block other than the file guard.
    pub conditional: bool,
}

/// filters system includes by surviving file provenance and `<bits/stdc++.h>` coverage.
pub struct IncludePruner;

impl IncludePruner {
    /// returns sorted unique include targets retained from `entry_file` and `live_files`.
    pub fn prune(
        entries: &[IncludeEntry],
        live_files: &HashSet<PathBuf>,
        entry_file: &Path,
        dedup: bool,
    ) -> Vec<String> {
        let entry_path = Self::canonical_path(entry_file);
        let live_set: HashSet<PathBuf> = live_files
            .iter()
            .map(|path| Self::canonical_path(path))
            .collect();

        let surviving: Vec<&IncludeEntry> = entries
            .iter()
            .filter(|entry| {
                let source_path = Self::canonical_path(&entry.source_file);
                source_path == entry_path || live_set.contains(&source_path)
            })
            .collect();

        let has_bits = surviving.iter().any(|entry| entry.header == BITS_HEADER);

        let mut unique = BTreeSet::new();
        for entry in surviving {
            let should_drop =
                dedup && has_bits && !entry.conditional && Self::is_standard(&entry.header);
            if !should_drop {
                unique.insert(entry.header.clone());
            }
        }
        unique.into_iter().collect()
    }

    /// checks whether a formatted include target names a standard C++ or C-compat header.
    fn is_standard(header: &str) -> bool {
        let inner = match header
            .strip_prefix('<')
            .and_then(|rest| rest.strip_suffix('>'))
        {
            Some(inner) => inner,
            None => return false,
        };
        STD_HEADERS.binary_search(&inner).is_ok()
    }

    /// returns the canonical path when resolvable, falling back to an owned copy.
    fn canonical_path(path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }
}

#[cfg(test)]
/// unit tests for system include provenance filtering and deduplication.
mod tests {
    use super::{IncludeEntry, IncludePruner, STD_HEADERS};
    use std::collections::HashSet;
    use std::path::PathBuf;

    /// verifies the standard header table stays strictly sorted for binary search.
    #[test]
    fn sorted_headers() {
        for pair in STD_HEADERS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "STD_HEADERS out of order: {} >= {}",
                pair[0],
                pair[1]
            );
        }
    }

    /// verifies includes from dead headers are pruned while entry and live headers remain.
    #[test]
    fn prune_dead() {
        let entry = PathBuf::from("main.cpp");
        let live_header = PathBuf::from("live.hpp");
        let dead_header = PathBuf::from("dead.hpp");

        let entries = vec![
            IncludeEntry {
                header: "<iostream>".to_string(),
                source_file: entry.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "<vector>".to_string(),
                source_file: live_header.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "<map>".to_string(),
                source_file: dead_header,
                conditional: false,
            },
        ];

        let mut live_files = HashSet::new();
        live_files.insert(live_header);

        let pruned = IncludePruner::prune(&entries, &live_files, &entry, true);
        assert_eq!(
            pruned,
            vec!["<iostream>".to_string(), "<vector>".to_string()]
        );
    }

    /// verifies `<bits/stdc++.h>` deduplicates standard headers while keeping extensions,
    /// POSIX headers, quoted includes, and conditional includes.
    #[test]
    fn dedup_bits() {
        let entry = PathBuf::from("main.cpp");
        let live_header = PathBuf::from("algo.hpp");

        let entries = vec![
            IncludeEntry {
                header: "<bits/stdc++.h>".to_string(),
                source_file: entry.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "<vector>".to_string(),
                source_file: live_header.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "<cstdint>".to_string(),
                source_file: live_header.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "<ext/pb_ds/assoc_container.hpp>".to_string(),
                source_file: live_header.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "<unistd.h>".to_string(),
                source_file: live_header.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "\"custom.hpp\"".to_string(),
                source_file: live_header.clone(),
                conditional: false,
            },
            IncludeEntry {
                header: "<algorithm>".to_string(),
                source_file: live_header.clone(),
                conditional: true,
            },
        ];

        let mut live_files = HashSet::new();
        live_files.insert(live_header);

        let deduped = IncludePruner::prune(&entries, &live_files, &entry, true);
        assert_eq!(
            deduped,
            vec![
                "\"custom.hpp\"".to_string(),
                "<algorithm>".to_string(),
                "<bits/stdc++.h>".to_string(),
                "<ext/pb_ds/assoc_container.hpp>".to_string(),
                "<unistd.h>".to_string(),
            ]
        );

        let all_kept = IncludePruner::prune(&entries, &live_files, &entry, false);
        assert!(all_kept.contains(&"<vector>".to_string()));
        assert!(all_kept.contains(&"<cstdint>".to_string()));
    }
}
