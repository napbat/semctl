//! Hosts that read their MCP servers from one JSON file: Cursor, VS Code,
//! `OpenCode`, and GitHub Copilot CLI.
//!
//! The driver adds, refreshes, or removes the `semctx` entry and keeps every
//! other key of the file. A file that is not plain JSON, such as JSON with
//! comments, is never rewritten: the host is unavailable, and the manual hint
//! prints the entry to add by hand. `serde_json` writes object keys in sorted
//! order, so a rewritten file can list its keys in another order.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use super::mcp_config::{ConfigShape, SERVER_NAME};
use super::{Host, HostStatus, is_on_path};
use crate::mcp::profile::McpClient;

/// Where a host keeps its MCP file, and how the driver tells that the host is
/// on this machine.
#[derive(Debug, Clone)]
pub(crate) struct ConfigFileHost {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) client: McpClient,
    pub(crate) shape: ConfigShape,
    /// The MCP file. `None` when the home or config directory is unknown.
    pub(crate) file: Option<PathBuf>,
    /// The directory that exists once the host has run.
    pub(crate) home: Option<PathBuf>,
    /// The command of the host, for a host that has not run yet.
    pub(crate) program: &'static str,
}

impl ConfigFileHost {
    fn file(&self) -> Result<&Path> {
        self.file
            .as_deref()
            .with_context(|| format!("no configuration directory for {}", self.label))
    }

    fn present(&self) -> bool {
        self.home.as_deref().is_some_and(Path::is_dir) || is_on_path(self.program)
    }

    /// The parsed file: an empty object when it does not exist yet.
    fn read(&self) -> Result<Map<String, Value>> {
        let path = self.file()?;
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        // Windows editors and PowerShell can write a UTF-8 byte order mark.
        // JSON parsers reject it, and the host reads the file with it.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        if text.trim().is_empty() {
            return Ok(Map::new());
        }
        match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(root)) => Ok(root),
            Ok(_) => bail!("{} is not a JSON object", path.display()),
            Err(error) => bail!(
                "{} is not plain JSON ({error}); add the semctx entry by hand",
                path.display()
            ),
        }
    }

    fn write(&self, root: Map<String, Value>) -> Result<()> {
        let path = self.file()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create {}", parent.display()))?;
        }
        let mut text = serde_json::to_string_pretty(&Value::Object(root))
            .context("serialize the host configuration")?;
        text.push('\n');
        std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
    }

    fn servers(root: &Map<String, Value>, shape: ConfigShape) -> Option<&Map<String, Value>> {
        root.get(shape.container_key()).and_then(Value::as_object)
    }

    /// Put the current entry in the file. The same call installs and updates.
    fn put_entry(&self) -> Result<()> {
        let mut root = self.read()?;
        let key = self.shape.container_key();
        let servers = root.entry(key).or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(servers) = servers else {
            bail!("`{key}` in {} is not a JSON object", self.file()?.display());
        };
        servers.insert(SERVER_NAME.into(), self.shape.entry());
        self.write(root)
    }
}

impl Host for ConfigFileHost {
    fn id(&self) -> &'static str {
        self.id
    }

    fn label(&self) -> &'static str {
        self.label
    }

    fn client(&self) -> McpClient {
        self.client
    }

    fn config_shape(&self) -> ConfigShape {
        self.shape
    }

    fn config_location(&self) -> String {
        self.file.as_deref().map_or_else(
            || format!("the MCP configuration of {}", self.label),
            |path| path.display().to_string(),
        )
    }

    fn status(&self) -> Result<HostStatus> {
        if !self.present() {
            return Ok(HostStatus::Unavailable(format!(
                "{} is not installed (no {} and no `{}` on PATH)",
                self.label,
                self.home.as_deref().map_or_else(
                    || "config directory".into(),
                    |home| home.display().to_string()
                ),
                self.program
            )));
        }
        let root = match self.read() {
            Ok(root) => root,
            Err(error) => return Ok(HostStatus::Unavailable(format!("{error:#}"))),
        };
        Ok(
            if Self::servers(&root, self.shape)
                .is_some_and(|servers| servers.contains_key(SERVER_NAME))
            {
                HostStatus::Installed
            } else {
                HostStatus::NotInstalled
            },
        )
    }

    fn install(&self) -> Result<()> {
        self.put_entry()
    }

    fn update(&self) -> Result<()> {
        self.put_entry()
    }

    fn uninstall(&self) -> Result<()> {
        let mut root = self.read()?;
        let key = self.shape.container_key();
        let removed = root
            .get_mut(key)
            .and_then(Value::as_object_mut)
            .is_some_and(|servers| servers.remove(SERVER_NAME).is_some());
        if removed {
            self.write(root)?;
        }
        Ok(())
    }

    fn manual_install_hint(&self) -> Option<String> {
        Some(format!(
            "Add this entry to {}, or run `semctl agents print-config {}`:\n{}",
            self.config_location(),
            self.id,
            self.shape.snippet()
        ))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{ConfigFileHost, Host, HostStatus};
    use crate::commands::install::mcp_config::ConfigShape;
    use crate::mcp::profile::McpClient;

    fn host(dir: &std::path::Path, shape: ConfigShape) -> ConfigFileHost {
        ConfigFileHost {
            id: "test",
            label: "Test host",
            client: McpClient::Cursor,
            shape,
            file: Some(dir.join("mcp.json")),
            home: Some(dir.to_path_buf()),
            program: "semctl-test-host-that-is-not-on-path",
        }
    }

    fn read(dir: &std::path::Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join("mcp.json")).unwrap()).unwrap()
    }

    #[test]
    fn install_adds_the_entry_and_keeps_every_other_server_and_key() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mcp.json"),
            r#"{"theme":"dark","servers":{"other":{"command":"other"}}}"#,
        )
        .unwrap();
        let host = host(dir.path(), ConfigShape::VsCode);
        assert!(matches!(host.status().unwrap(), HostStatus::NotInstalled));

        host.install().unwrap();

        let file = read(dir.path());
        assert_eq!(file["theme"], "dark");
        assert_eq!(file["servers"]["other"]["command"], "other");
        assert_eq!(file["servers"]["semctx"], ConfigShape::VsCode.entry());
        assert!(matches!(host.status().unwrap(), HostStatus::Installed));
    }

    #[test]
    fn install_reads_a_file_that_starts_with_a_byte_order_mark() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mcp.json"),
            "\u{feff}{\"servers\":{\"other\":{\"command\":\"other\"}}}",
        )
        .unwrap();
        let host = host(dir.path(), ConfigShape::VsCode);
        assert!(matches!(host.status().unwrap(), HostStatus::NotInstalled));

        host.install().unwrap();

        let file = read(dir.path());
        assert_eq!(file["servers"]["other"]["command"], "other");
        assert!(matches!(host.status().unwrap(), HostStatus::Installed));
    }

    #[test]
    fn uninstall_removes_only_the_semctx_entry() {
        let dir = tempfile::tempdir().unwrap();
        let host = host(dir.path(), ConfigShape::McpServers);
        std::fs::write(
            dir.path().join("mcp.json"),
            json!({"mcpServers": {"semctx": {}, "other": {"command": "x"}}}).to_string(),
        )
        .unwrap();

        host.uninstall().unwrap();

        assert_eq!(
            read(dir.path()),
            json!({"mcpServers": {"other": {"command": "x"}}})
        );
        assert!(matches!(host.status().unwrap(), HostStatus::NotInstalled));
    }

    #[test]
    fn a_file_with_comments_is_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let original = "{\n  // my servers\n  \"servers\": {}\n}\n";
        std::fs::write(dir.path().join("mcp.json"), original).unwrap();
        let host = host(dir.path(), ConfigShape::VsCode);

        assert!(matches!(host.status().unwrap(), HostStatus::Unavailable(_)));
        assert!(host.install().is_err());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("mcp.json")).unwrap(),
            original
        );
        let hint = host.manual_install_hint().unwrap();
        assert!(hint.contains("\"servers\""), "{hint}");
    }

    #[test]
    fn a_host_without_its_directory_or_command_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let mut host = host(dir.path(), ConfigShape::OpenCode);
        host.home = Some(dir.path().join("absent"));
        assert!(matches!(host.status().unwrap(), HostStatus::Unavailable(_)));
    }
}
