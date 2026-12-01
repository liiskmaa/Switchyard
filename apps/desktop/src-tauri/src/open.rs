//! Opens a workspace's worktree in another app (a terminal, an editor,
//! Finder) so the user can see its changes and run Git there.
//!
//! The webview only names a workspace and an app from a fixed list; the
//! directory comes from Core and must be a worktree under Core's own
//! workspaces directory. Nothing is run inside the workspace: macOS `open`
//! hands the folder to the app.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use switchyard_protocol::methods::{WorkspaceIdParams, WorkspacesGet};
use switchyard_protocol::model::{WorkspaceKind, WorkspaceStatus};
use tauri::State;
use uuid::Uuid;

use crate::bridge::Bridge;
use crate::commands::CommandError;

/// Apps a workspace can be opened in. Only these names reach `open -a`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenApp {
    Terminal,
    Iterm,
    VsCode,
    Phpstorm,
    Finder,
}

impl OpenApp {
    fn app_name(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::Iterm => "iTerm",
            Self::VsCode => "Visual Studio Code",
            Self::Phpstorm => "PhpStorm",
            Self::Finder => "Finder",
        }
    }
}

/// The worktree directory to open, or why it may not be opened.
fn openable_dir(
    workspaces_dir: &Path,
    kind: WorkspaceKind,
    status: WorkspaceStatus,
    path: &str,
) -> Result<PathBuf, String> {
    if kind != WorkspaceKind::Worktree {
        return Err("only Switchyard worktrees can be opened from here".into());
    }
    if status == WorkspaceStatus::Removed {
        return Err("this workspace's worktree was removed".into());
    }
    let dir = std::fs::canonicalize(path).map_err(|e| format!("{path} cannot be opened: {e}"))?;
    let root = std::fs::canonicalize(workspaces_dir)
        .map_err(|e| format!("workspaces directory unavailable: {e}"))?;
    if dir == root || !dir.starts_with(&root) || !dir.is_dir() {
        return Err(format!("{} is not inside Switchyard's workspaces directory", dir.display()));
    }
    Ok(dir)
}

/// Opens the workspace's worktree in `app`.
#[tauri::command]
pub async fn workspace_open(
    bridge: State<'_, Arc<Bridge>>,
    workspace_id: Uuid,
    app: OpenApp,
) -> Result<(), CommandError> {
    let client = bridge
        .client()
        .await
        .ok_or_else(|| CommandError::new("core_unavailable", "not connected to Switchyard Core"))?;
    let detail = client.call::<WorkspacesGet>(WorkspaceIdParams { workspace_id }).await?;
    let w = detail.workspace;
    let dir = openable_dir(&bridge.paths.workspaces_dir, w.kind, w.status, &w.path)
        .map_err(|e| CommandError::new("not_openable", e))?;
    let output = tokio::process::Command::new("/usr/bin/open")
        .arg("-a")
        .arg(app.app_name())
        .arg(&dir)
        .output()
        .await
        .map_err(|e| CommandError::new("open_failed", format!("could not run open: {e}")))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(CommandError::new(
            "open_failed",
            format!("could not open {} in {}: {}", dir.display(), app.app_name(), stderr.trim()),
        ))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sy-open-{}", Uuid::now_v7()));
        std::fs::create_dir_all(dir.join("workspaces/p/w")).unwrap();
        std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
        dir
    }

    #[test]
    fn opens_only_worktrees_under_the_workspaces_dir() {
        let t = temp();
        let root = t.join("workspaces");
        let ok = root.join("p/w");
        let (wt, ready) = (WorkspaceKind::Worktree, WorkspaceStatus::Ready);
        assert!(openable_dir(&root, wt, ready, ok.to_str().unwrap()).is_ok());
        assert!(openable_dir(&root, wt, ready, t.join("elsewhere").to_str().unwrap()).is_err());
        assert!(
            openable_dir(&root, wt, ready, root.join("p/w/../../../elsewhere").to_str().unwrap()).is_err()
        );
        assert!(openable_dir(&root, wt, ready, root.to_str().unwrap()).is_err());
        assert!(openable_dir(&root, WorkspaceKind::LegacyCheckout, ready, ok.to_str().unwrap()).is_err());
        assert!(openable_dir(&root, wt, WorkspaceStatus::Removed, ok.to_str().unwrap()).is_err());
        assert!(openable_dir(&root, wt, ready, root.join("p/missing").to_str().unwrap()).is_err());
        std::fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn app_names_come_from_the_fixed_list() {
        let app: OpenApp = serde_json::from_str("\"vs_code\"").unwrap();
        assert_eq!(app.app_name(), "Visual Studio Code");
        assert!(serde_json::from_str::<OpenApp>("\"Calculator\"").is_err());
    }
}
