//! Manta desktop app: boots the backend services on a tokio runtime and opens the GPUI window.
// Release builds on Windows: no console window. Debug keeps it for logs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod library;
mod panes;
mod run_history;
mod views;

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use gpui_kit::*;
use manta_app::agent::AgentBinaryCache;
use manta_app::er::store::{ErLayoutHandle, default_er_layouts_path};
use manta_app::mcp::{load_or_create_mcp_token, workspace_connection_info};
use manta_app::rewind::crypto::RewindKey;
use manta_app::rewind::store::RewindStore;
use manta_app::state::now_ms;
use manta_app::table_prefs::{TablePrefsHandle, default_table_prefs_path};
use manta_app::ui::assets::{MantaAssets, register_fonts};
use manta_app::ui::prefs::{UiPrefs, default_ui_prefs_path};
use manta_app::deep_link::parse_launch_args;
use manta_app::ui::shortcuts::{bind_keys, rebind_keys};
use manta_app::ui::theme_runtime::init_theme;
use manta_app::workspace_store::{OpenError, WorkspaceStore, default_workspace_path};
use manta_bridge::{BridgeConfig, BridgeHandle, BridgeServer};
use manta_core::agent::{AgentRegistry, SessionBundle};
use manta_core::approval::ApprovalManager;
use manta_core::driver::DriverRegistry;
use manta_core::ipc::UiEvent;
use manta_drivers::manager::ConnectionManager;
use manta_drivers::register_builtin_drivers;
use manta_drivers::ssh::SshTunnelManager;
use manta_drivers::store::{ConnectionStore, KeyringSecretStore, default_config_path};
use tokio::runtime::Handle;
use tokio::sync::mpsc::UnboundedReceiver;

const APPROVAL_TTL: Duration = Duration::from_secs(30 * 60);

/// Backend services owned by the window for the app's lifetime.
pub struct Services {
    pub runtime: Handle,
    pub store: Arc<ConnectionStore>,
    pub manager: Arc<ConnectionManager>,
    /// Shared with the drivers so the UI can trust an unknown SSH host key.
    pub ssh: Arc<SshTunnelManager>,
    pub approvals: ApprovalManager,
    /// Running bridge, or why it could not start (shown in the window).
    pub bridge: Result<Bridge, String>,
    pub agents: Arc<AgentRegistry>,
    /// Non-blocking cached agent binary detections + login-shell PATH, refreshed in background.
    pub agent_cache: Arc<RwLock<AgentBinaryCache>>,
    /// Manta's data directory (`<data_dir>/manta`); agent scratch directories live under it.
    pub data_dir: PathBuf,
    /// Directory of the app executable, where the `manta` CLI is expected.
    pub cli_bin_dir: PathBuf,
    /// Persisted per-table saved filters and conditional highlight rules.
    pub table_prefs: TablePrefsHandle,
    /// Persisted ER diagram card positions and display preferences.
    pub er_layouts: ErLayoutHandle,
    /// Encrypted local 7-day Data Rewind snapshot store.
    pub rewind: Arc<RewindStore>,
    /// Saved tabs and layouts; an error when another instance holds the lock (it never
    /// saves) or the file cannot be used.
    pub workspace: Result<Arc<WorkspaceStore>, OpenError>,
}

pub struct Bridge {
    /// Shared with the tokio tasks that revoke agent tokens.
    pub handle: Arc<BridgeHandle>,
    /// Taken by the shell, which forwards the events into the workspace.
    pub ui_events: Option<UnboundedReceiver<UiEvent>>,
}

/// Creates `dir` (and missing parents) and restricts it to the current user (0700).
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir)
}

/// `$XDG_RUNTIME_DIR/manta`, or `<data_dir>/manta/run` when that variable is unset or empty.
fn socket_dir(xdg_runtime_dir: Option<PathBuf>, data_dir: &Path) -> PathBuf {
    match xdg_runtime_dir.filter(|p| !p.as_os_str().is_empty()) {
        Some(runtime) => runtime.join("manta"),
        None => data_dir.join("manta").join("run"),
    }
}

fn bridge_socket_path(data_dir: &Path) -> PathBuf {
    socket_dir(
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        data_dir,
    )
    .join("bridge.sock")
}

async fn start_bridge(
    data_dir: &Path,
    drivers: Arc<ConnectionManager>,
    approvals: ApprovalManager,
) -> Result<Bridge, String> {
    let socket_path = bridge_socket_path(data_dir);
    if let Some(dir) = socket_path.parent() {
        ensure_private_dir(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let config = BridgeConfig::new(socket_path);
    let (handle, ui_events) = BridgeServer::start(config, drivers, approvals)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Bridge {
        handle: Arc::new(handle),
        ui_events: Some(ui_events),
    })
}

/// Hands this launch's arguments to the Manta already running (its bridge holds the socket),
/// so opening a file or link while Manta runs reuses its window. `true` when it took them.
async fn hand_launch_to_running_app(data_dir: &Path, args: Vec<String>) -> bool {
    use manta_core::ipc::{BridgeMethod, BridgeRequest, BridgeResponse};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let exchange = async {
        let stream = manta_bridge::connect(&bridge_socket_path(data_dir)).await.ok()?;
        let (r, mut w) = tokio::io::split(stream);
        let req = BridgeRequest {
            id: "launch".into(),
            token: String::new(),
            client_name: None,
            method: BridgeMethod::Launch { args },
        };
        let mut line = serde_json::to_string(&req).ok()?;
        line.push('\n');
        w.write_all(line.as_bytes()).await.ok()?;
        let mut reply = String::new();
        BufReader::new(r).read_line(&mut reply).await.ok()?;
        serde_json::from_str::<BridgeResponse>(&reply).ok().map(|r| r.ok)
    };
    tokio::time::timeout(Duration::from_secs(3), exchange)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// No separate title bar: the app draws the chrome in the sidebar header and the tab row
/// (client-side decorations on X11/Wayland, a transparent title bar with native traffic lights
/// centered in the 46px top row on macOS) and moves the window itself.
/// A platform that cannot honour client decorations falls back to server ones.
fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Manta".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(14.), px(21.5))),
        }),
        window_decorations: Some(WindowDecorations::Client),
        app_owns_titlebar_drag: true,
        app_id: Some(APP_ID.into()),
        icon: app_icon(),
        ..WindowOptions::default()
    }
}

/// Matches `assets/logo/manta.desktop` (Wayland app_id, X11 WM_CLASS).
const APP_ID: &str = "manta";
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/logo/desktop/manta-256.png");
#[cfg(target_os = "linux")]
const DESKTOP_ENTRY_TEMPLATE: &str = include_str!("../assets/logo/manta.desktop");

/// The X11 window icon (`_NET_WM_ICON`); Wayland docks take the icon from `manta.desktop`.
fn app_icon() -> Option<Arc<image::RgbaImage>> {
    match image::load_from_memory_with_format(APP_ICON_PNG, image::ImageFormat::Png) {
        Ok(img) => Some(Arc::new(img.into_rgba8())),
        Err(err) => {
            eprintln!("manta: window icon unavailable: {err}");
            None
        }
    }
}

/// Escapes an executable path for a Freedesktop `Exec=` line.
#[cfg(target_os = "linux")]
fn desktop_exec_value(exe: &Path) -> String {
    let raw = exe.to_string_lossy().replace('%', "%%");
    let needs_quote = raw.is_empty()
        || raw.chars().any(|c| {
            matches!(
                c,
                ' ' | '\t'
                    | '\n'
                    | '"'
                    | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
            )
        });
    if !needs_quote {
        return raw;
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for c in raw.chars() {
        match c {
            '\\' => out.push_str(r"\\\\"),
            '"' | '$' | '`' => {
                out.push_str(r"\\");
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Installs a user-local `manta.desktop` and hicolor icon when no system package provides
/// `manta.desktop`, so Wayland taskbars and app switchers resolve `app_id = "manta"`.
/// Returns `true` when either file was newly created.
#[cfg(target_os = "linux")]
fn ensure_linux_desktop_entry(
    data_dir: &Path,
    xdg_data_dirs: Option<&std::ffi::OsStr>,
    exe: &Path,
) -> std::io::Result<bool> {
    let desktop_rel = Path::new("applications").join(format!("{APP_ID}.desktop"));
    let system_dirs = xdg_data_dirs
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| std::ffi::OsStr::new("/usr/local/share:/usr/share"));
    if std::env::split_paths(system_dirs)
        .filter(|dir| !dir.as_os_str().is_empty() && dir != data_dir)
        .any(|dir| dir.join(&desktop_rel).is_file())
    {
        return Ok(false);
    }

    let mut changed = false;
    let icon_path = data_dir
        .join("icons/hicolor/256x256/apps")
        .join(format!("{APP_ID}.png"));
    if !icon_path.exists() {
        if let Some(parent) = icon_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&icon_path, APP_ICON_PNG)?;
        changed = true;
    }

    let desktop_path = data_dir.join(&desktop_rel);
    if !desktop_path.exists() {
        if let Some(parent) = desktop_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let exec_line = format!("Exec={}", desktop_exec_value(exe));
        let contents = DESKTOP_ENTRY_TEMPLATE.replace("Exec=manta-app", &exec_line);
        std::fs::write(&desktop_path, contents)?;
        changed = true;
    }

    Ok(changed)
}

#[cfg(target_os = "linux")]
fn register_linux_desktop_entry(data_dir: &Path, current_exe: &Path) {
    let launch_exe = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| current_exe.to_path_buf());
    match ensure_linux_desktop_entry(
        data_dir,
        std::env::var_os("XDG_DATA_DIRS").as_deref(),
        &launch_exe,
    ) {
        Ok(true) => {
            // Refresh KDE's service cache so the first launch picks up the icon immediately.
            let _ = std::process::Command::new("kbuildsycoca6")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        Ok(false) => {}
        Err(err) => eprintln!("manta: desktop entry setup skipped: {err}"),
    }
}

/// Startup after a relaunch, before any thread: drops the expected-version guard so agents and
/// terminals never inherit it, and skips update checks this session if the relaunch came up as
/// another version. On Windows, leaves the install folder: a folder that is a process's working
/// directory cannot be renamed, so no update could be put in place.
fn after_update_relaunch() {
    use manta_app::update::apply::{EXPECTED_ENV, SKIP_THIS_SESSION, skip_after_relaunch};
    use manta_app::update::version::VERSION;
    let expected = std::env::var(EXPECTED_ENV).ok();
    if expected.is_some() {
        // SAFETY: called first in `main`, before any thread is started.
        unsafe { std::env::remove_var(EXPECTED_ENV) };
    }
    if skip_after_relaunch(expected.as_deref(), VERSION) {
        eprintln!(
            "manta: update expected v{}, running v{VERSION}; skipping update checks",
            expected.unwrap_or_default()
        );
        SKIP_THIS_SESSION.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(windows)]
    if let (Some(dir), Ok(cwd)) = (
        std::env::current_exe().ok().and_then(|e| e.parent()?.canonicalize().ok()),
        std::env::current_dir(),
    ) && cwd.canonicalize().is_ok_and(|cwd| cwd.starts_with(&dir))
        && let Some(home) = dirs::home_dir()
        && let Err(e) = std::env::set_current_dir(&home)
    {
        eprintln!("manta: cannot leave the install folder for {}: {e}", home.display());
    }
}

fn main() {
    if std::env::args().skip(1).any(|a| a == "--version") {
        println!("manta-app {}", manta_app::update::version::VERSION);
        return;
    }
    after_update_relaunch();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the tokio runtime");
    let data_dir = dirs::data_dir().expect("cannot determine the data directory (is $HOME set?)");
    let config_path =
        default_config_path().expect("cannot determine the config directory (is $HOME set?)");
    let current_exe = std::env::current_exe().expect("cannot locate the app executable");
    let cli_bin_dir = current_exe
        .parent()
        .map(Path::to_path_buf)
        .expect("cannot locate the app executable");
    #[cfg(target_os = "linux")]
    register_linux_desktop_entry(&data_dir, &current_exe);

    let store = Arc::new(ConnectionStore::new(
        config_path,
        Arc::new(KeyringSecretStore),
    ));
    let ssh = Arc::new(SshTunnelManager::with_default_paths(
        &data_dir.join("manta"),
    ));
    let mut registry = DriverRegistry::new();
    register_builtin_drivers(&mut registry, ssh.clone());
    let manager = Arc::new(ConnectionManager::new(registry, store.clone()));
    let approvals = ApprovalManager::new(APPROVAL_TTL);
    let bridge = runtime.block_on(start_bridge(&data_dir, manager.clone(), approvals.clone()));
    if bridge.as_ref().is_err_and(|e| e.contains("already running"))
        && runtime.block_on(hand_launch_to_running_app(
            &data_dir,
            std::env::args().skip(1).collect(),
        ))
    {
        return;
    }
    let app_data_dir = data_dir.join("manta");
    SessionBundle::sweep_stale(&app_data_dir);
    let initial_prefs = default_ui_prefs_path()
        .map(|p| UiPrefs::load(&p))
        .unwrap_or_default();
    let agent_cache = Arc::new(RwLock::new(AgentBinaryCache::from_process_env(
        &initial_prefs.ai_agents,
    )));
    {
        let cache = agent_cache.clone();
        let ai_prefs = initial_prefs.ai_agents.clone();
        runtime.spawn_blocking(move || {
            let full = AgentBinaryCache::probe_full(&ai_prefs);
            if let Ok(mut guard) = cache.write() {
                *guard = full;
            }
        });
    }
    match &bridge {
        Ok(b) => {
            // Seed workspace MCP config & connections before opening the window so early
            // external MCP requests never race with Shell's async connection reload.
            let initial_conns = store.list().unwrap_or_default();
            b.handle.set_workspace_connections(
                initial_conns.iter().map(workspace_connection_info).collect(),
            );
            // Exclusions also gate in-app agents, so push them even when MCP is off.
            let token = if initial_prefs.mcp.enabled {
                load_or_create_mcp_token(&app_data_dir)
                    .map_err(|err| eprintln!("manta: cannot load MCP token: {err}"))
                    .ok()
            } else {
                None
            };
            b.handle.set_mcp_config(
                token.is_some(),
                token,
                initial_prefs.mcp.disabled_set(),
            );
            b.handle
                .set_agent_cross_connection(initial_prefs.mcp.agent_cross_connection);
        }
        Err(err) => {
            eprintln!("manta: agent bridge unavailable: {err}");
        }
    }

    let rewind = Arc::new(
        match RewindKey::load_or_create(&app_data_dir, Some(&KeyringSecretStore)) {
            Ok(key) => RewindStore::open(&app_data_dir.join("rewind.db"), key, now_ms()),
            Err(err) => {
                // An ephemeral key cannot decrypt after restart, so keep its snapshots in memory
                // instead of writing undecryptable rows into rewind.db.
                eprintln!(
                    "manta: rewind key unavailable, snapshots kept for this session only: {err}"
                );
                RewindStore::open_in_memory(
                    RewindKey::generate().expect("system randomness for rewind key"),
                )
            }
        },
    );

    let services = Services {
        runtime: runtime.handle().clone(),
        store,
        manager,
        ssh,
        approvals,
        bridge,
        agents: Arc::new(AgentRegistry::new()),
        agent_cache,
        data_dir: app_data_dir,
        cli_bin_dir,
        table_prefs: TablePrefsHandle::load(default_table_prefs_path()),
        er_layouts: ErLayoutHandle::load(default_er_layouts_path()),
        rewind,
        workspace: default_workspace_path()
            .ok_or(OpenError::Unavailable)
            .and_then(WorkspaceStore::open)
            .map(Arc::new),
    };
    gpui_kit::application()
        .with_assets(MantaAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            manta_app::ui::menu::bind_keys(cx);
            bind_keys(cx);
            let embedded_fonts = match register_fonts(cx) {
                Ok(()) => true,
                Err(err) => {
                    eprintln!("manta: embedded fonts unavailable, using system fonts: {err}");
                    false
                }
            };
            let initial_launch = parse_launch_args(std::env::args().skip(1));
            gpui_kit::open_window(window_options(), cx, |window, cx| {
                let prefs = init_theme(default_ui_prefs_path(), embedded_fonts, window, cx);
                // After `init_theme`, which sets the language of the license messages.
                manta_app::license::init(cx);
                if !prefs.shortcut_overrides.is_empty() {
                    rebind_keys(&prefs.shortcut_overrides, cx);
                }
                cx.new(|cx| panes::Shell::new(services, prefs, initial_launch, window, cx))
            })
            .expect("failed to open the main window");
            cx.activate(true);
        });
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{app_icon, ensure_private_dir, socket_dir, window_options};

    #[test]
    fn window_uses_the_manta_app_id_and_embedded_icon() {
        let icon = app_icon().expect("embedded icon decodes");
        assert_eq!((icon.width(), icon.height()), (256, 256));
        let options = window_options();
        assert_eq!(options.app_id.as_deref(), Some("manta"));
        assert!(options.icon.is_some());
    }

    #[test]
    fn socket_dir_prefers_xdg_runtime_dir_and_falls_back_to_data_dir() {
        let data = Path::new("/data");
        assert_eq!(
            socket_dir(Some("/run/user/1000".into()), data),
            PathBuf::from("/run/user/1000/manta")
        );
        assert_eq!(socket_dir(None, data), PathBuf::from("/data/manta/run"));
        assert_eq!(
            socket_dir(Some(PathBuf::new()), data),
            PathBuf::from("/data/manta/run")
        );
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_dir_creates_and_tightens_to_0700() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("manta").join("run");
        ensure_private_dir(&dir).expect("create");
        let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        ensure_private_dir(&dir).expect("existing dir");
        assert_eq!(mode(&dir), 0o700);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_desktop_entry_installs_icon_and_desktop_once() {
        use std::ffi::OsStr;

        use super::{APP_ICON_PNG, desktop_exec_value, ensure_linux_desktop_entry};

        let tmp = tempfile::tempdir().expect("tempdir");
        let data_dir = tmp.path().join("user-share");
        let sys_dir = tmp.path().join("sys-share");
        let exe = Path::new("/opt/manta/manta-app");

        assert!(
            ensure_linux_desktop_entry(&data_dir, Some(sys_dir.as_os_str()), exe)
                .expect("first install")
        );
        let desktop_path = data_dir.join("applications/manta.desktop");
        let icon_path = data_dir.join("icons/hicolor/256x256/apps/manta.png");
        let desktop = std::fs::read_to_string(&desktop_path).expect("read desktop");
        assert!(desktop.contains("Exec=/opt/manta/manta-app\n"));
        assert!(desktop.contains("Icon=manta\n"));
        assert!(desktop.contains("StartupWMClass=manta"));
        assert_eq!(std::fs::read(&icon_path).expect("read icon"), APP_ICON_PNG);

        // Second call is a no-op and preserves user edits.
        std::fs::write(&desktop_path, "custom").expect("customize");
        assert!(
            !ensure_linux_desktop_entry(&data_dir, Some(sys_dir.as_os_str()), exe)
                .expect("second install")
        );
        assert_eq!(
            std::fs::read_to_string(&desktop_path).expect("read custom"),
            "custom"
        );

        // System-wide desktop entry prevents user-local shadowing.
        let fresh_user = tmp.path().join("fresh-user-share");
        let sys_desktop = sys_dir.join("applications/manta.desktop");
        std::fs::create_dir_all(sys_desktop.parent().unwrap()).expect("sys dir");
        std::fs::write(&sys_desktop, "[Desktop Entry]\n").expect("sys desktop");
        assert!(
            !ensure_linux_desktop_entry(&fresh_user, Some(OsStr::new(&sys_dir)), exe)
                .expect("system desktop exists")
        );
        assert!(!fresh_user.exists());

        assert_eq!(
            desktop_exec_value(Path::new("/home/a b/100%/$manta")),
            "\"/home/a b/100%%/\\\\$manta\""
        );
    }
}
