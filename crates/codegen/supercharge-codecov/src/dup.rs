//! Self-contained duplicate-code scanner.
//!
//! Each file is normalized (trimmed, blank and comment-only lines dropped) and
//! hashed in 6-line sliding windows. Every `(file, window)` a hash occurs at is
//! recorded; two occurrences at a fixed offset form a pair, and consecutive
//! pairs with the same offset chain into a reported block, so only genuinely
//! identical runs are reported. A hash with too many occurrences is treated as
//! boilerplate and skipped, keeping the pairing work bounded.

use std::collections::HashMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// Minimum normalized lines for a duplicate block to be reported.
pub const MIN_BLOCK_LINES: usize = 6;

const WINDOW: usize = MIN_BLOCK_LINES;

const SOURCE_EXTS: &[&str] = &[
    "rs", "go", "py", "js", "jsx", "ts", "tsx", "java", "c", "h", "cpp", "hpp", "rb", "php", "sh",
];

const IGNORED_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    "vendor",
    "coverage",
    "venv",
    ".venv",
    "__pycache__",
];

/// Cap total segments so pathological boilerplate stays linear.
/// A window shared by more than this many places is boilerplate (repeated
/// braces or imports), not a meaningful duplicate; pairing it is quadratic.
const MAX_OCCURRENCES_PER_HASH: usize = 8;

/// Cap the walk so a workspace with vendored trees stays bounded.
const MAX_FILES: usize = 20_000;

const MAX_DEPTH: usize = 24;

#[derive(Clone, Debug, PartialEq)]
pub struct DupLocation {
    pub file: String,
    /// 1-based inclusive, in original file line numbers.
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DupBlock {
    pub locations: Vec<DupLocation>,
    pub lines: usize,
}

/// Scan `root` (optionally restricted to a `scope` path prefix) for duplicated
/// blocks. Returns the largest blocks first plus the total duplicated line
/// count across reported blocks.
pub fn scan_duplication(
    root: &Path,
    scope: Option<&str>,
    max_blocks: usize,
) -> (Vec<DupBlock>, usize) {
    let files = collect_source_files(root, scope);
    // window hash -> every `(file_idx, window_idx)` it occurs at, in scan order
    let mut occurrences: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
    let mut file_paths: Vec<String> = Vec::new();
    let mut line_maps: Vec<Vec<usize>> = Vec::new();

    for path in &files {
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        let (lines, map) = normalize_lines(&content);
        if lines.len() < WINDOW {
            continue;
        }
        let file_idx = file_paths.len();
        for start in 0..=(lines.len() - WINDOW) {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            lines[start..start + WINDOW].hash(&mut hasher);
            occurrences
                .entry(hasher.finish())
                .or_default()
                .push((file_idx, start));
        }
        file_paths.push(
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string(),
        );
        line_maps.push(map);
    }

    let mut pairs: Vec<(PairKey, usize, usize)> = Vec::new();
    for entries in occurrences.values() {
        // A hash shared by many windows is boilerplate (blank-ish lines), not a
        // meaningful duplicate; cap the pairing work.
        let entries = &entries[..entries.len().min(MAX_OCCURRENCES_PER_HASH)];
        for i in 0..entries.len() {
            for j in (i + 1)..entries.len() {
                let (file_a, window_a) = entries[i];
                let (file_b, window_b) = entries[j];
                let delta = window_b as isize - window_a as isize;
                pairs.push(((file_a, file_b, delta), window_a, window_b));
            }
        }
    }
    pairs.sort_unstable();

    let mut candidates: Vec<DupBlock> = Vec::new();
    let mut chain: Option<(PairKey, usize, usize, usize, usize)> = None;
    for &(key, window_a, window_b) in &pairs {
        match chain {
            Some((chain_key, start_a, start_b, last_a, last_b))
                if chain_key == key && last_a + 1 == window_a && last_b + 1 == window_b =>
            {
                chain = Some((chain_key, start_a, start_b, window_a, window_b));
            }
            _ => {
                if let Some(finished) = chain.take() {
                    push_block(finished, &file_paths, &line_maps, &mut candidates);
                }
                chain = Some((key, window_a, window_b, window_a, window_b));
            }
        }
    }
    if let Some(finished) = chain {
        push_block(finished, &file_paths, &line_maps, &mut candidates);
    }

    let mut blocks = dedup_overlaps(candidates);
    blocks.sort_by_key(|block| std::cmp::Reverse(block.lines));
    blocks.truncate(max_blocks);
    let total = blocks.iter().map(|block| block.lines).sum();
    (blocks, total)
}

/// `(file_a, file_b, window_b - window_a)`: windows with the same key sit at a
/// fixed offset from each other, so runs of them are genuinely identical.
type PairKey = (usize, usize, isize);

/// Convert a chained run of identical windows into a reported block.
fn push_block(
    (key, start_a, start_b, last_a, last_b): (PairKey, usize, usize, usize, usize),
    files: &[String],
    maps: &[Vec<usize>],
    out: &mut Vec<DupBlock>,
) {
    let (file_a, file_b, _) = key;
    let end_a = last_a + WINDOW - 1;
    let end_b = last_b + WINDOW - 1;
    let lines = end_a - start_a + 1;
    out.push(DupBlock {
        locations: vec![
            DupLocation {
                file: files[file_a].clone(),
                start: maps[file_a][start_a],
                end: maps[file_a][end_a],
            },
            DupLocation {
                file: files[file_b].clone(),
                start: maps[file_b][start_b],
                end: maps[file_b][end_b],
            },
        ],
        lines,
    });
}

/// Drop blocks whose span is contained in an already-accepted larger block in
/// the same file, keeping the maximal representatives. Accepted spans are
/// indexed per file so the check does not rescan every earlier block.
fn dedup_overlaps(mut candidates: Vec<DupBlock>) -> Vec<DupBlock> {
    // Largest first so a later, smaller block is dropped as contained.
    candidates.sort_by_key(|block| std::cmp::Reverse(block.lines));
    // file -> accepted spans that start there, so a lookup only scans the
    // spans whose start could contain this one.
    let mut by_file: HashMap<String, Vec<(usize, usize)>> = HashMap::new();
    let mut accepted: Vec<DupBlock> = Vec::new();
    for block in candidates {
        let contained = block
            .locations
            .iter()
            .all(|loc| span_contained(by_file.get(&loc.file), loc));
        if contained {
            continue;
        }
        for loc in &block.locations {
            by_file
                .entry(loc.file.clone())
                .or_default()
                .push((loc.start, loc.end));
        }
        accepted.push(block);
    }
    accepted
}

/// `true` when an accepted span in the same file fully covers `loc`.
fn span_contained(same_file: Option<&Vec<(usize, usize)>>, loc: &DupLocation) -> bool {
    let Some(spans) = same_file else {
        return false;
    };
    spans
        .iter()
        .any(|&(start, end)| loc.start >= start && loc.end <= end)
}

/// Trim each line and drop blank and comment-only lines, keeping the original
/// line numbers so reported ranges point at real source.
fn normalize_lines(content: &str) -> (Vec<String>, Vec<usize>) {
    let mut lines = Vec::new();
    let mut map = Vec::new();
    for (idx, raw) in content.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || is_comment_only(trimmed) {
            continue;
        }
        lines.push(trimmed.to_string());
        map.push(idx + 1);
    }
    (lines, map)
}

fn is_comment_only(line: &str) -> bool {
    ["//", "#", "/*", "*", "*/", "--", ";"]
        .iter()
        .any(|prefix| line.starts_with(prefix))
}

fn collect_source_files(root: &Path, scope: Option<&str>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    'walk: while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            if path.is_dir() {
                if should_descend(&name) {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if !has_source_ext(&name) {
                continue;
            }
            if let Some(scope) = scope
                && !in_scope(root, &path, scope)
            {
                continue;
            }
            files.push(path);
            if files.len() >= MAX_FILES {
                break 'walk;
            }
        }
    }
    files.sort();
    files
}

/// Vendor, cache and dot directories never hold the user's own sources; the
/// dot check catches `.cargo`, `.venv`, `.cargo-docker` and similar trees.
fn should_descend(name: &str) -> bool {
    !IGNORED_DIRS.contains(&name) && !name.starts_with('.')
}

fn has_source_ext(name: &str) -> bool {
    name.contains('.')
        && name
            .rsplit('.')
            .next()
            .is_some_and(|ext| SOURCE_EXTS.contains(&ext))
}

fn in_scope(root: &Path, path: &Path, scope: &str) -> bool {
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let scope = scope.trim_matches('/');
    relative.starts_with(Path::new(scope)) || relative == Path::new(scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_tree(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("codecov-dup-{name}-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    const SHARED: &str = "\
fn shared_work(a: u32, b: u32) -> u32 {
    let sum = a + b;
    let doubled = sum * 2;
    let shifted = doubled << 1;
    let mixed = shifted ^ 0xff;
    let final_value = mixed - 7;
    final_value
}";
    const UNIQUE: &str = "\
fn totally_different() -> u32 {
    1 + 2 + 3 + 4
}";

    #[test]
    fn finds_cross_file_duplicates_with_line_numbers() {
        let root = temp_tree("cross");
        write(&root.join("src/a.rs"), &format!("{SHARED}\n{UNIQUE}\n"));
        write(
            &root.join("src/b.rs"),
            &format!("{SHARED}\nfn other() {{}}\n"),
        );
        let (blocks, total) = scan_duplication(&root, None, 20);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].lines, 8);
        assert_eq!(total, 8);
        let files: Vec<&str> = blocks[0]
            .locations
            .iter()
            .map(|loc| loc.file.rsplit('/').next().unwrap())
            .collect();
        assert!(files.contains(&"a.rs") && files.contains(&"b.rs"));
        assert_eq!(blocks[0].locations[0].start, 1);
        assert_eq!(blocks[0].locations[0].end, 8);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn files_sharing_only_stray_lines_are_not_duplicates() {
        let root = temp_tree("stray");
        // Each window is unique to its file, so the two must not pair up even
        // though both contain lines that also appear elsewhere.
        let a = "fn alpha_one() {\n    let a1 = 1;\n    let a2 = 2;\n    let a3 = 3;\n    let a4 = 4;\n    let a5 = 5;\n    let a6 = 6;\n}\n";
        let b = "fn beta_one() {\n    let b1 = 11;\n    let b2 = 12;\n    let b3 = 13;\n    let b4 = 14;\n    let b5 = 15;\n    let b6 = 16;\n}\n";
        write(&root.join("src/a.rs"), a);
        write(&root.join("src/b.rs"), b);
        let (blocks, total) = scan_duplication(&root, None, 20);
        assert!(blocks.is_empty(), "unexpected blocks: {blocks:?}");
        assert_eq!(total, 0);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn dot_directories_are_pruned() {
        let root = temp_tree("dotdirs");
        write(&root.join("src/a.rs"), SHARED);
        write(&root.join(".cargo/vendor/b.rs"), SHARED);
        let (blocks, _) = scan_duplication(&root, None, 20);
        assert!(blocks.is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn reported_files_are_relative_to_the_root() {
        let root = temp_tree("relative");
        write(&root.join("src/a.rs"), &format!("{SHARED}\n{UNIQUE}\n"));
        write(&root.join("src/b.rs"), SHARED);
        let (blocks, _) = scan_duplication(&root, None, 20);
        assert_eq!(blocks.len(), 1);
        let file = &blocks[0].locations[0].file;
        assert_eq!(file, "src/a.rs");
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn unique_code_yields_no_blocks() {
        let root = temp_tree("unique");
        write(&root.join("src/a.rs"), UNIQUE);
        write(&root.join("src/b.rs"), "fn other_thing() -> u32 { 9 * 9 }");
        let (blocks, total) = scan_duplication(&root, None, 20);
        assert!(blocks.is_empty());
        assert_eq!(total, 0);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn ignores_build_dirs_and_non_source_files() {
        let root = temp_tree("ignore");
        write(&root.join("src/a.rs"), SHARED);
        write(&root.join("target/debug/generated.rs"), SHARED);
        write(&root.join("src/data.json"), "{}");
        let (blocks, _) = scan_duplication(&root, None, 20);
        assert!(blocks.is_empty());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn scope_restricts_the_scan() {
        let root = temp_tree("scope");
        write(&root.join("src/a.rs"), &format!("{SHARED}\n{UNIQUE}\n"));
        write(
            &root.join("tests/b.rs"),
            &format!("{SHARED}\nfn t() {{}}\n"),
        );
        let (blocks, _) = scan_duplication(&root, Some("src"), 20);
        assert!(blocks.is_empty());
        let (blocks, _) = scan_duplication(&root, None, 20);
        assert_eq!(blocks.len(), 1);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn blank_and_comment_lines_do_not_split_blocks() {
        let root = temp_tree("comments");
        write(
            &root.join("src/a.rs"),
            &format!("{SHARED}\n\n// a comment\n{UNIQUE}\n"),
        );
        write(
            &root.join("src/b.rs"),
            &format!("// leading comment\n{SHARED}\nfn x() {{}}\n"),
        );
        let (blocks, total) = scan_duplication(&root, None, 20);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].lines, 8);
        assert_eq!(total, 8);
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn same_file_disjoint_duplicates_are_reported() {
        let root = temp_tree("self");
        write(
            &root.join("src/a.rs"),
            &format!("{SHARED}\nfn glue() {{}}\n{SHARED}\n"),
        );
        let (blocks, _) = scan_duplication(&root, None, 20);
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].locations[0].file.ends_with("a.rs"));
        assert!(blocks[0].locations[1].file.ends_with("a.rs"));
        assert!(blocks[0].locations[0].end < blocks[0].locations[1].start);
        fs::remove_dir_all(&root).ok();
    }
}
