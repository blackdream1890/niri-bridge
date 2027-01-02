// SPDX-License-Identifier: GPL-3.0-or-later
//! Configuration operations shared by the desktop UI and paired layout updates.
use crate::{
    bridge::{Config, Connection, EdgeConfig, validate_edges},
    desktop, identity, pairing, transport,
};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::Command as Process,
    time::Duration,
};
use toml_edit::{DocumentMut, Item, value};

pub fn digest(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn revision(path: &Path) -> Result<String> {
    Ok(digest(&fs::read(path)?))
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub connection: Connection,
    pub activity_devices: Vec<PathBuf>,
    pub native_touchpads: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveRequest {
    pub revision: String,
    pub settings: Settings,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitializeRequest {
    pub settings: Settings,
    pub edge: EdgeConfig,
}
#[derive(Serialize)]
pub struct CertificateInfo {
    pub name: String,
    pub fingerprint: String,
    pub expires: String,
    pub pem: String,
}
#[derive(Serialize)]
pub struct View {
    pub revision: String,
    pub settings: Settings,
    pub edges: Vec<EdgeConfig>,
    pub peer_name: String,
    pub identity: Option<CertificateInfo>,
    pub peer: Option<CertificateInfo>,
    pub paired_devices: Vec<pairing::Summary>,
}

fn openssl(path: &Path, args: &[&str]) -> Result<String> {
    let mut command = Process::new("openssl");
    command
        .args(["x509", "-in"])
        .arg(path)
        .args(args)
        .env("LC_ALL", "C");
    crate::doctor::bounded_output(&mut command, Duration::from_secs(3))
        .context("certificate_invalid")
}
pub fn certificate(path: &Path) -> Result<CertificateInfo> {
    ensure!(fs::metadata(path)?.len() <= 65536, "certificate_invalid");
    let raw = fs::read_to_string(path)?;
    ensure!(!raw.contains("PRIVATE KEY"), "private_key_selected");
    let mut snapshot = tempfile::NamedTempFile::new()?;
    snapshot.write_all(raw.as_bytes())?;
    snapshot.flush()?;
    let path = snapshot.path();
    let cert = transport::load_certificate(path).context("certificate_invalid")?;
    let san = openssl(path, &["-noout", "-ext", "subjectAltName"])?;
    let names = san
        .split([',', '\n'])
        .filter_map(|v| v.trim().strip_prefix("DNS:"))
        .collect::<Vec<_>>();
    ensure!(names.len() == 1, "certificate_name_ambiguous");
    let name = names[0].trim().to_owned();
    ensure!(
        matches!(
            rustls::pki_types::ServerName::try_from(name.clone()),
            Ok(rustls::pki_types::ServerName::DnsName(_))
        ),
        "certificate_invalid"
    );
    ensure!(
        !name.contains('*') && name.len() <= 253,
        "certificate_invalid"
    );
    let expires = openssl(path, &["-noout", "-enddate"])?;
    Ok(CertificateInfo {
        name,
        fingerprint: digest(cert.as_ref()),
        expires: expires.trim().trim_start_matches("notAfter=").to_owned(),
        pem: openssl(path, &["-outform", "PEM"])?,
    })
}
pub fn view(path: &Path) -> Result<View> {
    let c = Config::load(path).context("config_invalid")?;
    let peer = certificate(&c.peer_certificate).ok().filter(|info| {
        c.paired_devices.is_empty()
            || c.paired_devices.iter().any(|p| {
                p.certificate == c.peer_certificate
                    && p.fingerprint == info.fingerprint
                    && p.name == info.name
            })
    });
    Ok(View {
        paired_devices: pairing::summaries(&c)?,
        revision: revision(path)?,
        settings: Settings {
            connection: c.connection,
            activity_devices: c.activity_devices,
            native_touchpads: c.native_touchpads,
        },
        edges: c.edges,
        peer_name: c.peer_name,
        identity: certificate(&c.certificate).ok(),
        peer,
    })
}
struct EditGuard(File);
impl Drop for EditGuard {
    fn drop(&mut self) {
        // A concurrently spawned child can inherit the open file description
        // before exec. Release explicitly on every path, including failed edits.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
fn lock(path: &Path) -> Result<EditGuard> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("edit.lock"))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "settings_permissions"
    );
    ensure!(
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "settings_busy"
    );
    Ok(EditGuard(file))
}
fn atomic(path: &Path, text: &str) -> Result<()> {
    let mut temporary = tempfile::NamedTempFile::new_in(path.parent().context("config_invalid")?)?;
    temporary.write_all(text.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary
        .persist(path)
        .map_err(|_| anyhow::anyhow!("settings_write_failed"))?;
    Ok(())
}
pub struct Prepared {
    path: PathBuf,
    before: String,
    next: String,
    pub before_revision: String,
    pub after_revision: String,
    _lock: EditGuard,
    committed: bool,
    finished: bool,
    target_outputs: Vec<String>,
}
impl Prepared {
    fn edit(
        path: &Path,
        expected: &str,
        edit: impl FnOnce(&mut DocumentMut) -> Result<()>,
    ) -> Result<Self> {
        let guard = lock(path)?;
        let before = fs::read_to_string(path)?;
        ensure!(digest(before.as_bytes()) == expected, "settings_conflict");
        let mut doc = before.parse::<DocumentMut>().context("config_invalid")?;
        pairing::sync_selected(&mut doc)?;
        edit(&mut doc)?;
        pairing::sync_selected(&mut doc)?;
        let next = doc.to_string();
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        temp.write_all(next.as_bytes())?;
        temp.as_file().sync_all()?;
        Config::load(temp.path()).context("config_invalid")?;
        Ok(Self {
            path: path.to_path_buf(),
            before,
            next: next.clone(),
            before_revision: expected.to_owned(),
            after_revision: digest(next.as_bytes()),
            _lock: guard,
            committed: false,
            finished: false,
            target_outputs: Vec::new(),
        })
    }
    pub fn commit(&mut self) -> Result<()> {
        if !self.target_outputs.is_empty() {
            let outputs = desktop::outputs()?;
            ensure!(
                self.target_outputs
                    .iter()
                    .all(|output| outputs.get(output).is_some_and(|o| o.logical.is_some())),
                "output_unavailable"
            );
        }
        ensure!(
            revision(&self.path)? == self.before_revision,
            "settings_conflict"
        );
        let backup = self.path.with_extension("before-ui.toml");
        if !backup.exists() {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(backup)?;
            f.write_all(self.before.as_bytes())?;
            f.sync_all()?;
        }
        atomic(&self.path, &self.next)?;
        self.committed = true;
        Ok(())
    }
    pub fn finish(mut self) {
        self.finished = true;
    }
}
impl Drop for Prepared {
    fn drop(&mut self) {
        if self.committed
            && !self.finished
            && revision(&self.path).is_ok_and(|r| r == self.after_revision)
        {
            let _ = atomic(&self.path, &self.before);
        }
    }
}
pub fn prepare_edges(path: &Path, expected: &str, edges: &[EdgeConfig]) -> Result<Prepared> {
    validate_edges(edges)?;
    let outputs = desktop::outputs()?;
    for edge in edges {
        let output = outputs
            .get(&edge.output)
            .and_then(|o| o.logical)
            .context("output_unavailable")?;
        let extent = if matches!(
            edge.boundary.edge,
            crate::geometry::Edge::Top | crate::geometry::Edge::Bottom
        ) {
            output.width
        } else {
            output.height
        };
        ensure!(
            (edge.boundary.end - edge.boundary.start) * extent as f64 >= 1.,
            "layout_invalid"
        );
    }
    let mut prepared = Prepared::edit(path, expected, |doc| {
        write_edges(doc, edges);
        Ok(())
    })?;
    prepared.target_outputs = edges.iter().map(|edge| edge.output.clone()).collect();
    Ok(prepared)
}

pub(crate) fn write_edges(doc: &mut DocumentMut, edges: &[EdgeConfig]) {
    fn clear_positions(table: &mut toml_edit::Table) {
        table.set_position(None);
        for (_, item) in table.iter_mut() {
            if let Some(table) = item.as_table_mut() {
                clear_positions(table);
            }
        }
    }
    fn replace(item: &mut Item, next: Item) {
        let decor = item.as_value().map(|value| value.decor().clone());
        *item = next;
        if let (Some(decor), Some(value)) = (decor, item.as_value_mut()) {
            *value.decor_mut() = decor;
        }
    }
    let mut previous = std::collections::BTreeMap::new();
    if let Some(table) = doc.remove("edge").and_then(|item| item.as_table().cloned()) {
        let id = table
            .get("id")
            .and_then(Item::as_str)
            .unwrap_or("default")
            .to_owned();
        previous.insert(id, table);
    }
    if let Some(tables) = doc.get("edges").and_then(Item::as_array_of_tables) {
        for table in tables {
            if let Some(id) = table.get("id").and_then(Item::as_str) {
                previous.insert(id.to_owned(), table.clone());
            }
        }
    }
    let mut tables = toml_edit::ArrayOfTables::new();
    for edge in edges {
        let mut table = previous.remove(&edge.id).unwrap_or_default();
        clear_positions(&mut table);
        replace(&mut table["id"], value(&edge.id));
        replace(&mut table["output"], value(&edge.output));
        replace(
            &mut table["boundary"]["edge"],
            value(edge.boundary.edge.as_str()),
        );
        replace(&mut table["boundary"]["start"], value(edge.boundary.start));
        replace(&mut table["boundary"]["end"], value(edge.boundary.end));
        tables.push(table);
    }
    doc["edges"] = Item::ArrayOfTables(tables);
}
fn settings(doc: &mut DocumentMut, s: &Settings) -> Result<()> {
    ensure!(
        !s.activity_devices.is_empty() && s.activity_devices.len() <= 32,
        "input_selection_empty"
    );
    ensure!(
        s.activity_devices
            .iter()
            .all(|p| p.is_absolute() && p.starts_with("/dev/input")),
        "input_path_invalid"
    );
    let address = match &s.connection {
        Connection::Listen { address } | Connection::Connect { address } => address,
    };
    ensure!(
        address.len() <= 300
            && !address.chars().any(char::is_whitespace)
            && address
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
                .is_some_and(|p| p > 0),
        "address_invalid"
    );
    if let Connection::Connect { address } = &s.connection {
        transport::validate_peer_address(address)?;
    }
    pairing::write_connection(doc, &s.connection);
    doc["native_touchpads"] = value(s.native_touchpads);
    let mut array = toml_edit::Array::new();
    for p in &s.activity_devices {
        array.push(p.to_str().context("input_path_invalid")?);
    }
    doc["activity_devices"] = Item::Value(array.into());
    Ok(())
}
pub fn save(path: &Path, request: SaveRequest) -> Result<String> {
    let mut prepared = Prepared::edit(path, &request.revision, |doc| {
        settings(doc, &request.settings)
    })?;
    prepared.commit()?;
    let result = prepared.after_revision.clone();
    prepared.finish();
    Ok(result)
}
pub fn import_peer(
    path: &Path,
    candidate: &Path,
    expected: &str,
    fingerprint: &str,
) -> Result<String> {
    let info = certificate(candidate)?;
    ensure!(info.fingerprint == fingerprint, "certificate_changed");
    let config = Config::load(path)?;
    ensure!(
        info.fingerprint != certificate(&config.certificate)?.fingerprint,
        "pair_same_device"
    );
    let mut prepared = Prepared::edit(path, expected, |doc| {
        pairing::add(doc, path.parent().context("config_invalid")?, &info)
    })?;
    prepared.commit()?;
    let revision = prepared.after_revision.clone();
    prepared.finish();
    Ok(revision)
}
pub fn select_peer(path: &Path, expected: &str, fingerprint: &str) -> Result<String> {
    let _running = crate::control::configuration_guard(path)?;
    let _idle = crate::control::stopped_guard()?;
    let mut prepared = Prepared::edit(path, expected, |doc| {
        pairing::select(doc, path.parent().context("config_invalid")?, fingerprint)
    })?;
    prepared.commit()?;
    let revision = prepared.after_revision.clone();
    prepared.finish();
    Ok(revision)
}
pub fn initialize(path: &Path, name: &str, request: InitializeRequest) -> Result<()> {
    ensure!(!path.exists(), "config_exists");
    validate_edges(std::slice::from_ref(&request.edge))?;
    let directory = path.parent().context("config_invalid")?;
    if !directory.exists() {
        fs::create_dir_all(directory)?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    let mut doc = DocumentMut::new();
    doc["certificate"] = value("identity.pem");
    doc["private_key"] = value("identity.key.pem");
    doc["peer_certificate"] = value("peer.pem");
    doc["peer_name"] = value("unpaired");
    settings(&mut doc, &request.settings)?;
    write_edges(&mut doc, &[request.edge]);
    if !directory.join("identity.pem").exists() {
        identity::create(directory, name)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(doc.to_string().as_bytes())?;
    file.sync_all()?;
    Ok(())
}
pub fn error_code(error: &anyhow::Error) -> &'static str {
    const CODES: &[&str] = &[
        "certificate_invalid",
        "certificate_changed",
        "private_key_selected",
        "certificate_name_ambiguous",
        "config_invalid",
        "settings_permissions",
        "settings_busy",
        "settings_conflict",
        "settings_write_failed",
        "layout_invalid",
        "layout_count_invalid",
        "layout_ids_invalid",
        "layout_overlap",
        "output_unavailable",
        "input_selection_empty",
        "input_path_invalid",
        "address_invalid",
        "peer_address_required",
        "pair_same_device",
        "peer_not_found",
        "peer_certificate_changed",
        "sharing_running",
        "config_exists",
        "session_locked",
        "peer_offline",
        "desk_preview_failed",
        "desk_network_down",
        "desk_unreachable",
        "desk_refused",
        "desk_timeout",
        "authentication_failed",
        "protocol_mismatch",
        "desk_address_required",
        "desk_missing_peer",
        "layout_unconfirmed",
    ];
    for cause in error.chain() {
        let text = cause.to_string();
        if let Some(code) = CODES.iter().find(|c| text == **c) {
            return code;
        }
    }
    "operation_failed"
}
#[derive(Subcommand)]
pub enum Command {
    /// Preview a paired host's active desk without joining or saving.
    PreviewDesk {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        hub: String,
        #[arg(long, default_value = "")]
        address: String,
        #[arg(long, default_value_t = 42420)]
        port: u16,
    },
    Show {
        #[arg(long)]
        config: PathBuf,
    },
    Save {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        request: PathBuf,
    },
    Certificate {
        path: PathBuf,
    },
    ImportPeer {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        candidate: PathBuf,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        fingerprint: String,
    },
    SelectPeer {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        fingerprint: String,
    },
    Initialize {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long)]
        request: PathBuf,
    },
}
pub fn run(command: Command) {
    let outcome = (|| -> Result<serde_json::Value> {
        Ok(match command {
            Command::PreviewDesk {
                config,
                hub,
                address,
                port,
            } => crate::bridge::preview_desk(&config, &hub, &address, port)?,
            Command::Show { config } => serde_json::to_value(view(&config)?)?,
            Command::Save { config, request } => {
                serde_json::json!({"revision":save(&config,serde_json::from_slice(&fs::read(request)?)?)?})
            }
            Command::Certificate { path } => serde_json::to_value(certificate(&path)?)?,
            Command::ImportPeer {
                config,
                candidate,
                revision,
                fingerprint,
            } => {
                serde_json::json!({"revision":import_peer(&config,&candidate,&revision,&fingerprint)?})
            }
            Command::SelectPeer {
                config,
                revision,
                fingerprint,
            } => {
                serde_json::json!({"revision":select_peer(&config, &revision, &fingerprint)?})
            }
            Command::Initialize {
                config,
                name,
                request,
            } => {
                initialize(&config, &name, serde_json::from_slice(&fs::read(request)?)?)?;
                serde_json::json!({})
            }
        })
    })();
    let result = match outcome {
        Ok(data) => serde_json::json!({"ok":true,"data":data}),
        Err(error) => serde_json::json!({"ok":false,"error":error_code(&error)}),
    };
    println!("{result}");
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path,"# Keep this comment\ncertificate = 'identity.pem'\nprivate_key = 'identity.key.pem'\npeer_certificate = 'peer.pem'\npeer_name = 'desktop'\nactivity_devices = ['/dev/input/by-path/test-kbd']\nnative_touchpads = true\n[connection]\nmode = 'connect'\naddress = 'desktop.local:42420'\n[edge]\noutput = 'screen'\nboundary = { edge = 'top', start = 0.0, end = 1.0 }\n").unwrap();
        (directory, path)
    }
    #[test]
    fn legacy_edge_migrates_to_multiple_connections_without_losing_comments_or_identity_settings() {
        let (_directory, path) = config();
        let original = fs::read_to_string(&path)
            .unwrap()
            .replace("[edge]", "# Edge note\n[edge]")
            .replace("output = 'screen'", "output = 'screen' # Output note");
        fs::write(&path, &original).unwrap();
        let legacy = Config::load(&path).unwrap();
        assert_eq!(legacy.edges.len(), 1);
        assert_eq!(legacy.edges[0].id, "default");
        let mut second = legacy.edges[0].clone();
        second.id = "side".into();
        second.output = "portrait".into();
        second.boundary.edge = crate::geometry::Edge::Right;
        second.boundary.start = 0.7;
        let mut edges = vec![legacy.edges[0].clone(), second];
        let mut prepared = Prepared::edit(&path, &revision(&path).unwrap(), |doc| {
            write_edges(doc, &edges);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        prepared.commit().unwrap();
        prepared.finish();
        let next = Config::load(&path).unwrap();
        assert_eq!(next.edges.len(), 2);
        assert_eq!(next.edges[1].id, "side");
        assert_eq!(next.edges[1].output, "portrait");
        assert_eq!(next.private_key, legacy.private_key);
        assert_eq!(next.peer_certificate, legacy.peer_certificate);
        let text = fs::read_to_string(&path).unwrap();
        for comment in ["# Keep this comment", "# Edge note", "# Output note"] {
            assert!(text.contains(comment));
        }
        edges.reverse();
        let mut prepared = Prepared::edit(&path, &revision(&path).unwrap(), |doc| {
            write_edges(doc, &edges);
            Ok(())
        })
        .unwrap();
        prepared.commit().unwrap();
        prepared.finish();
        assert!(fs::read_to_string(&path).unwrap().contains("# Output note"));
        assert_eq!(Config::load(&path).unwrap().edges[0].id, "side");
    }

    #[test]
    fn legacy_and_new_edge_sections_cannot_silently_override_each_other() {
        let (_directory, path) = config();
        let original = fs::read_to_string(&path).unwrap();
        fs::write(&path, original + "\n[[edges]]\nid = 'second'\noutput = 'portrait'\nboundary = { edge = 'right', start = 0.7, end = 1.0 }\n").unwrap();
        assert!(Config::load(&path).is_err());
    }

    #[test]
    fn completed_transaction_releases_its_lock_even_if_a_spawn_inherited_the_descriptor() {
        let (_directory, path) = config();
        let prepared = Prepared::edit(&path, &revision(&path).unwrap(), |_| Ok(())).unwrap();
        // A concurrent fork can retain the same open file description until exec.
        let inherited = prepared._lock.0.try_clone().unwrap();
        assert!(lock(&path).is_err());
        prepared.finish();
        assert!(lock(&path).is_ok());
        drop(inherited);
    }
    #[test]
    fn edit_guard_releases_the_lock_before_a_transaction_has_been_prepared() {
        let (_directory, path) = config();
        let guard = lock(&path).unwrap();
        let inherited = guard.0.try_clone().unwrap();
        assert!(lock(&path).is_err());
        // Failed preparation drops this guard without constructing Prepared.
        drop(guard);
        assert!(lock(&path).is_ok());
        drop(inherited);
    }
    #[test]
    fn staged_config_is_not_visible_until_committed_and_unfinished_commit_rolls_back() {
        let (_directory, path) = config();
        let original = fs::read_to_string(&path).unwrap();
        let hash = revision(&path).unwrap();
        {
            let mut prepared = Prepared::edit(&path, &hash, |doc| {
                doc["edge"]["boundary"]["start"] = value(0.1);
                Ok(())
            })
            .unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), original);
            prepared.commit().unwrap();
            assert!(
                fs::read_to_string(&path)
                    .unwrap()
                    .contains("# Keep this comment")
            );
            assert_ne!(revision(&path).unwrap(), hash);
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
    #[test]
    fn stale_revision_and_external_edit_are_never_overwritten() {
        let (_directory, path) = config();
        let hash = revision(&path).unwrap();
        assert!(Prepared::edit(&path, "stale", |_| Ok(())).is_err());
        let mut prepared = Prepared::edit(&path, &hash, |doc| {
            doc["edge"]["output"] = value("other");
            Ok(())
        })
        .unwrap();
        prepared.commit().unwrap();
        let user_edit = fs::read_to_string(&path).unwrap() + "\n# External edit\n";
        fs::write(&path, &user_edit).unwrap();
        drop(prepared);
        assert_eq!(fs::read_to_string(&path).unwrap(), user_edit);
    }
    #[test]
    fn confirmed_commit_preserves_other_settings_and_initial_backup() {
        let (_directory, path) = config();
        let original = fs::read_to_string(&path).unwrap();
        let hash = revision(&path).unwrap();
        let mut prepared = Prepared::edit(&path, &hash, |doc| {
            doc["edge"]["boundary"]["edge"] = value("bottom");
            Ok(())
        })
        .unwrap();
        prepared.commit().unwrap();
        prepared.finish();
        let next = Config::load(&path).unwrap();
        assert_eq!(next.edges[0].boundary.edge, crate::geometry::Edge::Bottom);
        assert!(next.native_touchpads);
        assert_eq!(next.peer_name, "desktop");
        assert_eq!(
            fs::read_to_string(path.with_extension("before-ui.toml")).unwrap(),
            original
        );
    }
    #[test]
    fn wildcard_peer_addresses_are_rejected_without_overwriting_saved_settings() {
        let (_directory, path) = config();
        let original = fs::read(&path).unwrap();
        for address in ["0.0.0.0:42420", "[::]:42420", "[0:0:0:0:0:0:0:0]:42420"] {
            let mut settings = view(&path).unwrap().settings;
            settings.connection = Connection::Connect {
                address: address.into(),
            };
            let error = save(
                &path,
                SaveRequest {
                    revision: revision(&path).unwrap(),
                    settings,
                },
            )
            .unwrap_err();
            assert_eq!(error_code(&error), "peer_address_required");
            assert!(fs::read(&path).unwrap() == original);
        }
        for address in ["0.0.0.0:42420", "[::]:42420"] {
            let mut settings = view(&path).unwrap().settings;
            settings.connection = Connection::Listen {
                address: address.into(),
            };
            save(
                &path,
                SaveRequest {
                    revision: revision(&path).unwrap(),
                    settings,
                },
            )
            .unwrap();
        }
    }
    #[test]
    fn pairing_binds_the_reviewed_fingerprint_and_never_imports_a_private_key() {
        let (directory, path) = config();
        let other = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        for path in [directory.path(), other.path()] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        identity::create(directory.path(), "local").unwrap();
        identity::create(other.path(), "peer").unwrap();
        let candidate = other.path().join("identity.pem");
        let hash = revision(&path).unwrap();
        assert!(import_peer(&path, &candidate, &hash, "wrong-fingerprint").is_err());
        assert!(!directory.path().join("peer.pem").exists());
        assert!(certificate(&other.path().join("identity.key.pem")).is_err());
        let info = certificate(&candidate).unwrap();
        assert_eq!(info.name, "peer");
        import_peer(&path, &candidate, &hash, &info.fingerprint).unwrap();
        assert_eq!(Config::load(&path).unwrap().peer_name, "peer");
        assert_eq!(
            certificate(&Config::load(&path).unwrap().peer_certificate)
                .unwrap()
                .fingerprint,
            info.fingerprint
        );
    }
    #[test]
    fn paired_layout_snapshots_commit_and_rollback_with_the_same_configuration() {
        use std::os::unix::fs::PermissionsExt;
        let (directory, path) = config();
        let other = tempfile::tempdir().unwrap();
        for directory in [directory.path(), other.path()] {
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        }
        identity::create(directory.path(), "local").unwrap();
        identity::create(other.path(), "other").unwrap();
        let candidate = other.path().join("identity.pem");
        let info = certificate(&candidate).unwrap();
        import_peer(
            &path,
            &candidate,
            &revision(&path).unwrap(),
            &info.fingerprint,
        )
        .unwrap();
        let original = fs::read(&path).unwrap();
        let mut edges = Config::load(&path).unwrap().edges;
        edges[0].boundary.edge = crate::geometry::Edge::Bottom;
        let mut side = edges[0].clone();
        side.id = "side".into();
        side.boundary.edge = crate::geometry::Edge::Left;
        edges.push(side);
        {
            let mut prepared = Prepared::edit(&path, &revision(&path).unwrap(), |doc| {
                write_edges(doc, &edges);
                Ok(())
            })
            .unwrap();
            prepared.commit().unwrap();
            let config = Config::load(&path).unwrap();
            assert_eq!(config.paired_devices[0].edges.len(), 2);
            assert_eq!(
                config.paired_devices[0].edges[0].boundary.edge,
                crate::geometry::Edge::Bottom
            );
            // An unacknowledged paired transaction restores snapshots and runtime values together.
        }
        assert!(fs::read(&path).unwrap() == original);
        let mut prepared = Prepared::edit(&path, &revision(&path).unwrap(), |doc| {
            write_edges(doc, &edges);
            Ok(())
        })
        .unwrap();
        prepared.commit().unwrap();
        prepared.finish();
        let config = Config::load(&path).unwrap();
        assert_eq!(config.edges.len(), 2);
        assert_eq!(config.paired_devices[0].edges.len(), 2);
        let alternative = tempfile::tempdir().unwrap();
        fs::set_permissions(alternative.path(), fs::Permissions::from_mode(0o700)).unwrap();
        identity::create(alternative.path(), "alternative").unwrap();
        let candidate = alternative.path().join("identity.pem");
        let alternative = certificate(&candidate).unwrap();
        import_peer(
            &path,
            &candidate,
            &revision(&path).unwrap(),
            &alternative.fingerprint,
        )
        .unwrap();
        let choose = |fingerprint: &str| {
            let mut prepared = Prepared::edit(&path, &revision(&path).unwrap(), |doc| {
                pairing::select(doc, path.parent().unwrap(), fingerprint)
            })
            .unwrap();
            prepared.commit().unwrap();
            prepared.finish();
        };
        choose(&alternative.fingerprint);
        let mut alternate_edge = Config::load(&path).unwrap().edges[0].clone();
        alternate_edge.boundary.edge = crate::geometry::Edge::Right;
        let mut prepared = Prepared::edit(&path, &revision(&path).unwrap(), |doc| {
            write_edges(doc, &[alternate_edge]);
            Ok(())
        })
        .unwrap();
        prepared.commit().unwrap();
        prepared.finish();
        choose(&info.fingerprint);
        let restored = Config::load(&path).unwrap();
        assert_eq!(restored.edges.len(), 2);
        assert_eq!(
            restored.edges[0].boundary.edge,
            crate::geometry::Edge::Bottom
        );
        choose(&alternative.fingerprint);
        let restored = Config::load(&path).unwrap();
        assert_eq!(restored.edges.len(), 1);
        assert_eq!(
            restored.edges[0].boundary.edge,
            crate::geometry::Edge::Right
        );
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("# Keep this comment")
        );
    }
}
