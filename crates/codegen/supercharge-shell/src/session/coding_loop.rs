//! One-step turn undo and the core coding tool list.
//!
//! A clean git worktree gets one `supercharge:` commit after the turn.
//! A dirty worktree keeps a pre-image of only the files the turn touched.
//! `/undo` restores that one step and then forgets it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

pub const CORE_TOOLS: &[&str] = &[
    "read_file",
    "grep",
    "search_replace",
    "bash",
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

/// A missing file means core, unless this session already has MCP servers.
pub fn resolve_profile(home: &Path, mcp_configured: bool) -> ToolProfile {
    read_profile(home).unwrap_or(if mcp_configured {
        ToolProfile::Full
    } else {
        ToolProfile::Core
    })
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
    Files { cwd: PathBuf, files: Vec<FilePreimage> },
}

fn arm_path(home: &Path) -> PathBuf {
    home.join("turn-arm.json")
}

fn undo_path(home: &Path) -> PathBuf {
    home.join("turn-undo.json")
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).current_dir(cwd).output().ok()?;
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
    let clean = git(cwd, &["status", "--porcelain"]).unwrap_or_default().is_empty();
    let arm = TurnArm {
        cwd: cwd.to_path_buf(),
        head,
        clean,
        prompt_line: commit_message(prompt),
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
    let stat = git(&arm.cwd, &["diff", "--stat"])?;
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
            let committed = git(&arm.cwd, &["diff", "--stat", "HEAD~1"]).unwrap_or(stat);
            return Some(format!("Committed the turn.\n{committed}"));
        }
        // Leave the worktree edits in place when commit cannot run (for example no git identity).
        let _ = git_ok(&arm.cwd, &["reset"]);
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
    let stat = if stat.is_empty() {
        git(&arm.cwd, &["status", "--short"]).unwrap_or_default()
    } else {
        stat
    };
    let lead = if saved {
        "Turn changed files. /undo restores this turn."
    } else {
        "Turn changed files."
    };
    Some(format!("{lead}\n{stat}"))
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
    let record: UndoRecord = serde_json::from_slice(&bytes).map_err(|_| "Nothing to undo.".to_string())?;
    match record {
        UndoRecord::Commit { cwd: saved, files } => {
            if !same_dir(&saved, cwd) {
                return Err("The saved turn is for a different directory.".into());
            }
            let cwd = &saved;
            let subject = git(cwd, &["log", "-1", "--format=%s"]).ok_or("This folder is not a git repo.")?;
            if !subject.starts_with("supercharge:") {
                return Err("HEAD is not the supercharge turn commit. Refusing to reset.".into());
            }
            let clean = git(cwd, &["status", "--porcelain"]).unwrap_or_default().is_empty();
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
    fn missing_profile_follows_mcp() {
        let dir = std::env::temp_dir().join(format!("sc-profile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(resolve_profile(&dir, false), ToolProfile::Core);
        assert_eq!(resolve_profile(&dir, true), ToolProfile::Full);
        write_profile(&dir, ToolProfile::Core).unwrap();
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
                .args(["-c", "user.email=t@example.com", "-c", "user.name=t", "commit", "-m", "base"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(&file, "dirty\n").unwrap();
        arm_turn(&home, &root, "edit the note");
        fs::write(&file, "edited\n").unwrap();
        finish_turn(&home, &[(file.display().to_string(), Some("dirty\n".into()))]);
        undo(&home, &root).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "dirty\n");
        let _ = fs::remove_dir_all(&root);
    }
}
