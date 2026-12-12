//! One-step turn undo and the core coding tool list.
//!
//! A clean git worktree gets one `supercharge:` commit after the turn.
//! A dirty worktree keeps a pre-image of only the files the turn touched.
//! `/undo` restores that one step and then forgets it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Model-facing names, as the default agent registers them. The shell tool is
/// `run_terminal_command` (see `bash_tool_config` in supercharge-agent), not `bash`;
/// a name that does not match here silently removes that tool from every request.
/// The `core_tools_match_the_default_registry` test keeps this list in step.
pub const CORE_TOOLS: &[&str] = &[
    "read_file",
    "grep",
    "list_dir",
    "search_replace",
    "run_terminal_command",
    "get_command_or_subagent_output",
    "kill_command_or_subagent",
    "spawn_subagent",
    "ask_user_question",
    "enter_plan_mode",
    "exit_plan_mode",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolProfile {
    Core,
    Full,
}

pub fn filter_core_tools(
    defs: Vec<supercharge_tool_types::definition::ToolDefinition>,
) -> Vec<supercharge_tool_types::definition::ToolDefinition> {
    defs.into_iter()
        .filter(|def| CORE_TOOLS.contains(&def.function.name.as_str()))
        .collect()
}

pub fn profile_path(home: &Path) -> PathBuf {
    home.join("tool-profile")
}

pub fn read_profile(home: &Path) -> Option<ToolProfile> {
    let text = fs::read_to_string(profile_path(home)).ok()?;
    match text.trim() {
        "core" => Some(ToolProfile::Core),
        "full" => Some(ToolProfile::Full),
        _ => None,
    }
}

pub fn write_profile(home: &Path, profile: ToolProfile) -> std::io::Result<()> {
    fs::create_dir_all(home)?;
    let word = match profile {
        ToolProfile::Core => "core",
        ToolProfile::Full => "full",
    };
    fs::write(profile_path(home), word)
}

/// A missing file means the full tool list, so every tool reaches the model.
/// The core list is opt-in through `/tools core`.
pub fn resolve_profile(home: &Path, _mcp_configured: bool) -> ToolProfile {
    read_profile(home).unwrap_or(ToolProfile::Full)
}

pub fn commit_message(prompt: &str) -> String {
    let line = prompt.lines().next().unwrap_or("").trim();
    let mut msg = format!("supercharge: {line}");
    if msg.chars().count() > 72 {
        msg = msg.chars().take(72).collect();
    }
    msg
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct TurnArm {
    cwd: PathBuf,
    head: String,
    clean: bool,
    prompt_line: String,
    /// `git status --porcelain` at the start of the turn. Used to ignore
    /// dirt that was already there.
    #[serde(default)]
    status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct FilePreimage {
    path: String,
    content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum UndoRecord {
    Commit {
        cwd: PathBuf,
        #[serde(default)]
        files: Vec<FilePreimage>,
    },
    Files {
        cwd: PathBuf,
        files: Vec<FilePreimage>,
    },
}

fn arm_path(home: &Path) -> PathBuf {
    home.join("turn-arm.json")
}

fn undo_path(home: &Path) -> PathBuf {
    home.join("turn-undo.json")
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn git_ok(cwd: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn arm_turn(home: &Path, cwd: &Path, prompt: &str) {
    let Some(head) = git(cwd, &["rev-parse", "HEAD"]) else {
        let _ = fs::remove_file(arm_path(home));
        return;
    };
    let status = git(cwd, &["status", "--porcelain"]).unwrap_or_default();
    let clean = status.is_empty();
    let arm = TurnArm {
        cwd: cwd.to_path_buf(),
        head,
        clean,
        prompt_line: commit_message(prompt),
        status,
    };
    if let Ok(bytes) = serde_json::to_vec(&arm) {
        let _ = fs::create_dir_all(home);
        let _ = fs::write(arm_path(home), bytes);
    }
}

/// Commit when the tree started clean, otherwise remember pre-images.
/// Returns the line to show the user, when the turn changed files.
pub fn finish_turn(home: &Path, files: &[(String, Option<String>)]) -> Option<String> {
    let bytes = fs::read(arm_path(home)).ok()?;
    let _ = fs::remove_file(arm_path(home));
    let arm: TurnArm = serde_json::from_slice(&bytes).ok()?;
    git(&arm.cwd, &["diff", "--stat"])?;
    let dirty_now = !git(&arm.cwd, &["status", "--porcelain"])
        .unwrap_or_default()
        .is_empty();
    if !dirty_now {
        return None;
    }
    if arm.clean && git_ok(&arm.cwd, &["add", "-A"]) {
        if git_ok(&arm.cwd, &["commit", "-m", &arm.prompt_line]) {
            let record = UndoRecord::Commit {
                cwd: arm.cwd.clone(),
                files: preimages(&arm.cwd, files),
            };
            if let Ok(bytes) = serde_json::to_vec(&record) {
                let _ = fs::write(undo_path(home), bytes);
            }
            return encode_turn_files(&arm.cwd, "Committed the turn.", "HEAD~1", false, None)
                .or_else(|| Some("Committed the turn.".to_string()));
        }
        // Leave the worktree edits in place when commit cannot run (for example no git identity).
        let _ = git_ok(&arm.cwd, &["reset"]);
    }
    let now = git(&arm.cwd, &["status", "--porcelain"]).unwrap_or_default();
    let mut only = paths_changed_since(&arm.status, &now);
    for (path, _) in files {
        if let Some(rel) = path_inside_cwd(&arm.cwd, path) {
            only.insert(rel);
        }
    }
    if only.is_empty() {
        return None;
    }
    let safe = preimages(&arm.cwd, files);
    let saved = !safe.is_empty();
    if saved {
        let record = UndoRecord::Files {
            cwd: arm.cwd.clone(),
            files: safe,
        };
        if let Ok(bytes) = serde_json::to_vec(&record) {
            let _ = fs::write(undo_path(home), bytes);
        }
    }
    let lead = if saved {
        "Turn changed files. /undo restores this turn."
    } else {
        "Turn changed files."
    };
    encode_turn_files(&arm.cwd, lead, "HEAD", true, Some(&only))
        .or_else(|| Some(format!("{lead}")))
}

/// Paths whose porcelain line differs from the start of the turn.
fn paths_changed_since(before: &str, after: &str) -> std::collections::HashSet<String> {
    let earlier = porcelain_map(before);
    porcelain_map(after)
        .into_iter()
        .filter(|(path, line)| earlier.get(path) != Some(line))
        .map(|(path, _)| path)
        .collect()
}

fn porcelain_map(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for line in text.lines() {
        let Some(path) = status_path(line) else {
            continue;
        };
        map.insert(path, line.to_string());
    }
    map
}

fn status_path(line: &str) -> Option<String> {
    let rest = line.get(3..)?.trim().trim_matches('"');
    let path = rest
        .rsplit(" -> ")
        .next()
        .unwrap_or(rest)
        .trim()
        .trim_matches('"');
    if path.is_empty() {
        None
    } else {
        Some(path.to_string())
    }
}

/// Marker the pager uses to draw a clickable file brief instead of raw git status.
pub const TURN_FILES_MARK: &str = "\u{1}SC_TURN_FILES\n";

/// One path in the end-of-turn card.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnFileChange {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    /// `text`, `binary`, or `dir`.
    pub kind: String,
    /// Capped `+`/`-` body. Empty for images, other non-text, and directories.
    pub diff: String,
}

/// Structured end-of-turn file card. The hook message is this, prefixed with [`TURN_FILES_MARK`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TurnFilesNote {
    pub cwd: String,
    pub lead: String,
    pub files: Vec<TurnFileChange>,
}

pub fn parse_turn_files_note(message: &str) -> Option<TurnFilesNote> {
    let json = message.strip_prefix(TURN_FILES_MARK)?;
    serde_json::from_str(json).ok()
}

const DIFF_LINE_CAP: usize = 80;
const FILE_CAP: usize = 40;

fn encode_turn_files(
    cwd: &Path,
    lead: &str,
    rev: &str,
    include_untracked: bool,
    only: Option<&std::collections::HashSet<String>>,
) -> Option<String> {
    let files = collect_turn_files(cwd, rev, include_untracked, only);
    if files.is_empty() {
        return None;
    }
    let note = TurnFilesNote {
        cwd: cwd.display().to_string(),
        lead: lead.to_string(),
        files,
    };
    let json = serde_json::to_string(&note).ok()?;
    Some(format!("{TURN_FILES_MARK}{json}"))
}

fn collect_turn_files(
    cwd: &Path,
    rev: &str,
    include_untracked: bool,
    only: Option<&std::collections::HashSet<String>>,
) -> Vec<TurnFileChange> {
    let mut files = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let numstat = git(cwd, &["diff", "--numstat", rev]).unwrap_or_default();
    for line in numstat.lines() {
        if files.len() >= FILE_CAP {
            break;
        }
        let mut parts = line.split('\t');
        let added_raw = parts.next().unwrap_or("");
        let removed_raw = parts.next().unwrap_or("");
        let path = parts.next().unwrap_or("");
        let path = numstat_path(path);
        if path.is_empty() || !seen.insert(path.to_string()) {
            continue;
        }
        if only.is_some_and(|keep| !keep.contains(path)) {
            continue;
        }
        let binary_stat = added_raw == "-" || removed_raw == "-";
        let added = added_raw.parse().unwrap_or(0);
        let removed = removed_raw.parse().unwrap_or(0);
        files.push(tracked_change(cwd, rev, path, added, removed, binary_stat));
    }
    if include_untracked {
        let porcelain = git(cwd, &["status", "--porcelain"]).unwrap_or_default();
        for line in porcelain.lines() {
            if files.len() >= FILE_CAP {
                break;
            }
            let Some(path) = untracked_path(line) else {
                continue;
            };
            if !seen.insert(path.to_string()) {
                continue;
            }
            if only.is_some_and(|keep| !keep.contains(path)) {
                continue;
            }
            files.push(untracked_change(cwd, path));
        }
    }
    files
}

fn numstat_path(raw: &str) -> &str {
    raw.rsplit(" => ").next().unwrap_or(raw).trim()
}

fn tracked_change(
    cwd: &Path,
    rev: &str,
    path: &str,
    added: u32,
    removed: u32,
    binary_stat: bool,
) -> TurnFileChange {
    let full = cwd.join(path);
    if binary_stat || is_non_text_path(&full) {
        return TurnFileChange {
            path: path.to_string(),
            added: 0,
            removed: 0,
            kind: "binary".to_string(),
            diff: String::new(),
        };
    }
    let raw = git(cwd, &["diff", "--no-color", "--unified=1", rev, "--", path]).unwrap_or_default();
    TurnFileChange {
        path: path.to_string(),
        added,
        removed,
        kind: "text".to_string(),
        diff: cap_diff_body(&raw),
    }
}

fn untracked_change(cwd: &Path, path: &str) -> TurnFileChange {
    if path.ends_with('/') {
        return TurnFileChange {
            path: path.to_string(),
            added: 0,
            removed: 0,
            kind: "dir".to_string(),
            diff: String::new(),
        };
    }
    let full = cwd.join(path);
    if is_non_text_path(&full) {
        return TurnFileChange {
            path: path.to_string(),
            added: 0,
            removed: 0,
            kind: "binary".to_string(),
            diff: String::new(),
        };
    }
    match text_as_additions(&full) {
        Some((added, diff)) => TurnFileChange {
            path: path.to_string(),
            added,
            removed: 0,
            kind: "text".to_string(),
            diff,
        },
        None => TurnFileChange {
            path: path.to_string(),
            added: 0,
            removed: 0,
            kind: "binary".to_string(),
            diff: String::new(),
        },
    }
}

fn untracked_path(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("?? ")?.trim();
    if rest.is_empty() { None } else { Some(rest) }
}

fn is_non_text_path(path: &Path) -> bool {
    if is_non_text_name(path) {
        return true;
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    use std::io::Read;
    let mut buf = [0_u8; 8192];
    let n = file.read(&mut buf).unwrap_or(0);
    buf[..n].contains(&0)
}

fn is_non_text_name(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "avif"
            | "ico"
            | "bmp"
            | "pdf"
            | "zip"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "7z"
            | "rar"
            | "wasm"
            | "so"
            | "dll"
            | "exe"
            | "bin"
            | "mp3"
            | "mp4"
            | "webm"
            | "mov"
            | "ogg"
            | "wav"
            | "flac"
            | "ttf"
            | "otf"
            | "woff"
            | "woff2"
    )
}

fn text_as_additions(path: &Path) -> Option<(u32, String)> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() > 1_000_000 || bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    let mut added = 0_u32;
    let mut diff = String::new();
    let mut shown = 0_usize;
    for line in text.lines() {
        added = added.saturating_add(1);
        if shown < DIFF_LINE_CAP {
            diff.push('+');
            diff.push_str(line);
            diff.push('\n');
            shown += 1;
        }
    }
    if added as usize > DIFF_LINE_CAP {
        diff.push_str("…\n");
    }
    Some((added, diff))
}

fn cap_diff_body(raw: &str) -> String {
    let mut out = String::new();
    let mut shown = 0_usize;
    let mut truncated = false;
    for line in raw.lines() {
        if line.starts_with("diff ")
            || line.starts_with("index ")
            || line.starts_with("+++")
            || line.starts_with("---")
            || line.starts_with("Binary files")
        {
            continue;
        }
        let keep = line.starts_with('+')
            || line.starts_with('-')
            || line.starts_with(' ')
            || line.starts_with('@');
        if !keep {
            continue;
        }
        if shown >= DIFF_LINE_CAP {
            truncated = true;
            break;
        }
        out.push_str(line);
        out.push('\n');
        shown += 1;
    }
    if truncated {
        out.push_str("…\n");
    }
    out
}

fn preimages(cwd: &Path, files: &[(String, Option<String>)]) -> Vec<FilePreimage> {
    files
        .iter()
        .filter_map(|(path, content)| {
            let path = path_inside_cwd(cwd, path)?;
            Some(FilePreimage {
                path,
                content: content.clone(),
            })
        })
        .collect()
}

fn write_preimages(cwd: &Path, files: &[FilePreimage]) -> Result<(), String> {
    for file in files {
        if !is_safe_rel(&file.path) {
            continue;
        }
        let path = cwd.join(&file.path);
        match &file.content {
            Some(text) => {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(&path, text).map_err(|e| e.to_string())?;
            }
            None => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

fn is_safe_rel(path: &str) -> bool {
    let p = Path::new(path);
    !p.is_absolute() && !path.split(['/', '\\']).any(|part| part == "..")
}

/// Keep a relative path, or an absolute path that sits inside `cwd`.
fn path_inside_cwd(cwd: &Path, path: &str) -> Option<String> {
    if is_safe_rel(path) {
        return Some(path.to_string());
    }
    let abs = Path::new(path);
    if !abs.is_absolute() {
        return None;
    }
    let rel = abs.strip_prefix(cwd).ok()?;
    let text = rel.to_string_lossy();
    if text.is_empty() || !is_safe_rel(&text) {
        return None;
    }
    Some(text.into_owned())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

pub fn undo(home: &Path, cwd: &Path) -> Result<String, String> {
    let bytes = fs::read(undo_path(home)).map_err(|_| "Nothing to undo.".to_string())?;
    let record: UndoRecord =
        serde_json::from_slice(&bytes).map_err(|_| "Nothing to undo.".to_string())?;
    match record {
        UndoRecord::Commit { cwd: saved, files } => {
            if !same_dir(&saved, cwd) {
                return Err("The saved turn is for a different directory.".into());
            }
            let cwd = &saved;
            let subject =
                git(cwd, &["log", "-1", "--format=%s"]).ok_or("This folder is not a git repo.")?;
            if !subject.starts_with("supercharge:") {
                return Err("HEAD is not the supercharge turn commit. Refusing to reset.".into());
            }
            let clean = git(cwd, &["status", "--porcelain"])
                .unwrap_or_default()
                .is_empty();
            if !clean {
                return Err("The worktree changed after that commit. Refusing to reset.".into());
            }
            if !git_ok(cwd, &["reset", "--hard", "HEAD~1"]) {
                return Err("git reset failed.".into());
            }
            write_preimages(cwd, &files)?;
            let _ = fs::remove_file(undo_path(home));
            Ok("Restored the repo to the commit before the last turn.".into())
        }
        UndoRecord::Files { cwd: saved, files } => {
            if !same_dir(&saved, cwd) {
                return Err("The saved turn is for a different directory.".into());
            }
            write_preimages(&saved, &files)?;
            let _ = fs::remove_file(undo_path(home));
            Ok("Restored the files from before the last turn.".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_message_is_one_short_line() {
        let msg = commit_message("fix the parser\nand more");
        assert_eq!(msg, "supercharge: fix the parser");
        let long = commit_message(&"x".repeat(200));
        assert!(long.chars().count() <= 72);
        assert!(long.starts_with("supercharge: "));
    }

    #[test]
    fn core_filter_drops_other_tools() {
        let keep = supercharge_tool_types::definition::ToolDefinition::function(
            "read_file",
            None::<String>,
            serde_json::json!({}),
        );
        let drop = supercharge_tool_types::definition::ToolDefinition::function(
            "web_search",
            None::<String>,
            serde_json::json!({}),
        );
        let out = filter_core_tools(vec![keep, drop]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].function.name, "read_file");
    }

    #[test]
    fn missing_profile_means_full_and_core_is_opt_in() {
        let dir = std::env::temp_dir().join(format!("sc-profile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(resolve_profile(&dir, false), ToolProfile::Full);
        assert_eq!(resolve_profile(&dir, true), ToolProfile::Full);
        write_profile(&dir, ToolProfile::Core).unwrap();
        assert_eq!(resolve_profile(&dir, false), ToolProfile::Core);
        assert_eq!(resolve_profile(&dir, true), ToolProfile::Core);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exit_reminder_tells_the_editor_to_implement() {
        let text = crate::session::plan_mode::plan_mode_exit_reminder_template();
        assert!(text.contains("Implement the plan file"));
        assert!(text.contains("Do not rewrite the plan"));
    }

    #[test]
    fn untracked_status_drops_question_marks() {
        assert_eq!(untracked_path("?? public/a.png"), Some("public/a.png"));
        assert_eq!(untracked_path(" M src/main.rs"), None);
    }

    #[test]
    fn images_are_not_text_diffs() {
        assert!(is_non_text_name(Path::new("public/docs/shot.webp")));
        assert!(is_non_text_name(Path::new("a.PNG")));
        assert!(!is_non_text_name(Path::new("notes.md")));
        let body =
            cap_diff_body("diff --git a/n b/n\n+++ b/n\n@@ -1 +1,2 @@\n keep\n+added\n-gone\n");
        assert!(body.contains("+added"));
        assert!(body.contains("-gone"));
        assert!(!body.contains("diff --git"));
    }

    #[test]
    fn turn_files_note_round_trips() {
        let note = TurnFilesNote {
            cwd: "/repo".to_string(),
            lead: "Turn changed files.".to_string(),
            files: vec![TurnFileChange {
                path: "a.md".to_string(),
                added: 2,
                removed: 1,
                kind: "text".to_string(),
                diff: "+hi\n-old\n".to_string(),
            }],
        };
        let encoded = format!("{TURN_FILES_MARK}{}", serde_json::to_string(&note).unwrap());
        assert_eq!(parse_turn_files_note(&encoded), Some(note));
        assert!(parse_turn_files_note("Turn changed files.").is_none());
    }

    fn git_repo(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "sc-turn-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        assert!(
            Command::new("git")
                .args(["init"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(root.join("kept.txt"), "old\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "kept.txt"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args([
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "user.name=t",
                    "commit",
                    "-m",
                    "base"
                ])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        (root, home)
    }

    #[test]
    fn dirty_tree_with_no_turn_edits_shows_nothing() {
        let (root, home) = git_repo("unchanged");
        fs::write(root.join("kept.txt"), "already dirty\n").unwrap();
        arm_turn(&home, &root, "hi");
        assert!(finish_turn(&home, &[]).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dirty_tree_lists_only_the_file_this_turn_added() {
        let (root, home) = git_repo("added");
        fs::write(root.join("kept.txt"), "already dirty\n").unwrap();
        arm_turn(&home, &root, "add a note");
        fs::write(root.join("new.txt"), "fresh\n").unwrap();
        let note = finish_turn(
            &home,
            &[(
                root.join("new.txt").display().to_string(),
                Some(String::new()),
            )],
        )
        .expect("turn added a file");
        let parsed = parse_turn_files_note(&note).expect("file card");
        let paths: Vec<_> = parsed.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, vec!["new.txt"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn undo_writes_back_an_absolute_path_inside_the_repo() {
        let root = std::env::temp_dir().join(format!("supercharge-undo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let file = root.join("note.txt");
        fs::write(&file, "before\n").unwrap();
        assert!(
            Command::new("git")
                .args(["init"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["add", "note.txt"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args([
                    "-c",
                    "user.email=t@example.com",
                    "-c",
                    "user.name=t",
                    "commit",
                    "-m",
                    "base"
                ])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(&file, "dirty\n").unwrap();
        arm_turn(&home, &root, "edit the note");
        fs::write(&file, "edited\n").unwrap();
        finish_turn(
            &home,
            &[(file.display().to_string(), Some("dirty\n".into()))],
        );
        undo(&home, &root).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "dirty\n");
        let _ = fs::remove_dir_all(&root);
    }
}
