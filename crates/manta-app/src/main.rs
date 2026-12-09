//! Manta desktop app: boots the backend services on a tokio runtime and opens the GPUI window.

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

async fn start_bridge(
    data_dir: &Path,
    drivers: Arc<ConnectionManager>,
    approvals: ApprovalManager,
) -> Result<Bridge, String> {
    let dir = socket_dir(
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        data_dir,
    );
    ensure_private_dir(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let config = BridgeConfig::new(dir.join("bridge.sock"));
    let (handle, ui_events) = BridgeServer::start(config, drivers, approvals)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Bridge {
        handle: Arc::new(handle),
        ui_events: Some(ui_events),
    })
}

/// No separate title bar: the app draws the chrome in the sidebar header and the tab row
/// (client-side decorations on X11/Wayland, a transparent title bar with native traffic lights
/// centered in the 42px top row on macOS) and moves the window itself.
/// A platform that cannot honour client decorations falls back to server ones.
fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Manta".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.), px(14.))),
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

/// The X11 window icon (`_NET_WM_ICON`); Wayland docks take the icon from `manta.desktop`.
fn app_icon() -> Option<Arc<image::RgbaImage>> {
    let png = include_bytes!("../assets/logo/desktop/manta-256.png");
    match image::load_from_memory_with_format(png, image::ImageFormat::Png) {
        Ok(img) => Some(Arc::new(img.into_rgba8())),
        Err(err) => {
            eprintln!("manta: window icon unavailable: {err}");
            None
        }
    }
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the tokio runtime");
    let data_dir = dirs::data_dir().expect("cannot determine the data directory (is $HOME set?)");
    let config_path =
        default_config_path().expect("cannot determine the config directory (is $HOME set?)");
    let cli_bin_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .expect("cannot locate the app executable");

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
            if initial_prefs.mcp.enabled {
                match load_or_create_mcp_token(&app_data_dir) {
                    Ok(tok) => {
                        b.handle.set_mcp_config(
                            true,
                            Some(tok),
                            initial_prefs.mcp.disabled_set(),
                        );
                    }
                    Err(err) => eprintln!("manta: cannot load MCP token: {err}"),
                }
            }
        }
        Err(err) => {
            eprintln!("manta: agent bridge unavailable: {err}");
        }
    }

    let rewind_key = RewindKey::load_or_create(&app_data_dir, Some(&KeyringSecretStore))
        .unwrap_or_else(|err| {
            eprintln!("manta: rewind key unavailable, using ephemeral key: {err}");
            RewindKey::generate().expect("system randomness for rewind key")
        });
    let rewind = Arc::new(RewindStore::open(
        &app_data_dir.join("rewind.db"),
        rewind_key,
        now_ms(),
    ));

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
}
