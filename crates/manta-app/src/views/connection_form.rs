//! "New connection" / "Edit connection" form. Field values and validation live in the
//! GPUI-free [`ConnectionForm`]; this view owns the text inputs and saves through
//! [`ConnectionStore`] off the UI thread.

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, tooltip_sized};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use manta_app::ui::menu::{DropdownMenuExt as _, MenuItem};
use manta_app::ui::switch::MantaSwitch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::connection_dialog::{
    FormTab, Picker, ResultTone, TabMarker, TestResult, TestState, first_error_tab_for_engine,
    tab_marker, tabs_for_engine, test_result,
};
use manta_app::connection_url::{REDIS_URL_FIELDS, connection_url, parse_for_engine};
use manta_app::form::{
    CloudOAuthLaunch, ConnectionForm, Field, FieldError, OAuthUiStatus, SshAuth, StoredSecrets,
    TunnelMode, default_port, engine_label, format_oauth_status_pill,
};
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, danger_button, engine_badge, env_dot, ghost_button, icon_button,
    outline_button, pill, primary_button,
};
use manta_app::ui::shortcuts::{
    ConfirmSelection, ENGINE_PICKER, SelectLeft, SelectNext, SelectPrev, SelectRight,
};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::{Palette, TypeRole};
use manta_core::MantaError;
use manta_core::connection::{AccessMode, ConnectionConfig, EngineKind, EnvTag};
use manta_core::engine_spec::{
    CloudFieldKind, CloudFieldSpec, CloudFormSpec, ConnectionFormKind, ExtraFieldSpec,
};
use manta_drivers::http::MantaHttpClient;
use manta_drivers::manager::ConnectionManager;
use manta_drivers::oauth::{
    OAuthFlowHandle, OAuthProviderConfig, run_browser_pkce_flow,
    run_snowflake_external_browser_flow,
};
use manta_drivers::ssh::SshTunnelManager;
use manta_drivers::store::ConnectionStore;
use tokio::runtime::Handle;

use crate::views::engine_picker;

/// Emitted to the shell when the form is done (or, for `DeleteRequested`, asks it to act).
pub enum FormEvent {
    /// A new connection was saved under this id.
    Saved(String),
    /// An edited connection was saved; `secrets_edited` is true when a secret was set or
    /// cleared.
    Updated {
        old: Box<ConnectionConfig>,
        new: Box<ConnectionConfig>,
        secrets_edited: bool,
    },
    /// The edit form's Delete button: the shell confirms and deletes this connection id.
    DeleteRequested(String),
    Cancelled,
}

/// Height of the dialog body, fixed so switching steps or tabs does not resize the panel.
const BODY_HEIGHT: f32 = 420.;

/// Placeholder of a secret field whose value is stored (edit mode).
const UNCHANGED: &str = mark("(unchanged)");

/// A secret field of the form.
#[derive(Clone, Copy)]
enum Secret {
    Password,
    SqlcipherKey,
    SshPassword,
    SshPassphrase,
    JumpSshPassword,
    JumpSshPassphrase,
    TlsClientKey,
}

impl Secret {
    fn is_set(self, s: &StoredSecrets) -> bool {
        match self {
            Self::Password => s.password,
            Self::SqlcipherKey => s.sqlcipher_key,
            Self::SshPassword => s.ssh_password,
            Self::SshPassphrase => s.ssh_passphrase,
            Self::JumpSshPassword => s.jump_ssh_password,
            Self::JumpSshPassphrase => s.jump_ssh_passphrase,
            Self::TlsClientKey => s.tls_client_key,
        }
    }

    fn set(self, s: &mut StoredSecrets) {
        let flag = match self {
            Self::Password => &mut s.password,
            Self::SqlcipherKey => &mut s.sqlcipher_key,
            Self::SshPassword => &mut s.ssh_password,
            Self::SshPassphrase => &mut s.ssh_passphrase,
            Self::JumpSshPassword => &mut s.jump_ssh_password,
            Self::JumpSshPassphrase => &mut s.jump_ssh_passphrase,
            Self::TlsClientKey => &mut s.tls_client_key,
        };
        *flag = true;
    }

    /// Placeholder while nothing is stored for it.
    fn placeholder(self) -> &'static str {
        match self {
            Self::Password => tr("Password"),
            Self::SqlcipherKey => tr("SQLCipher key (optional)"),
            Self::SshPassword => tr("SSH password"),
            Self::SshPassphrase => tr("Key passphrase (optional)"),
            Self::JumpSshPassword => tr("Jump host password"),
            Self::JumpSshPassphrase => tr("Jump key passphrase (optional)"),
            Self::TlsClientKey => tr("Client key path (mTLS)"),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::SqlcipherKey => "sqlcipher-key",
            Self::SshPassword => "ssh-password",
            Self::SshPassphrase => "ssh-passphrase",
            Self::JumpSshPassword => "jump-ssh-password",
            Self::JumpSshPassphrase => "jump-ssh-passphrase",
            Self::TlsClientKey => "tls-client-key",
        }
    }

    fn input(self, inputs: &Inputs) -> &Entity<InputState> {
        match self {
            Self::Password => &inputs.password,
            Self::SqlcipherKey => &inputs.sqlcipher_key,
            Self::SshPassword => &inputs.ssh_password,
            Self::SshPassphrase => &inputs.ssh_passphrase,
            Self::JumpSshPassword => &inputs.jump_password,
            Self::JumpSshPassphrase => &inputs.jump_passphrase,
            Self::TlsClientKey => &inputs.tls_client_key,
        }
    }
}

/// Edit mode: the saved config, which secrets it has stored, and which of those the user
/// marked to be removed. Only these flags reach the form, never the secret values.
struct Editing {
    original: ConnectionConfig,
    stored: StoredSecrets,
    cleared: StoredSecrets,
}

struct Inputs {
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    database: Entity<InputState>,
    file_path: Entity<InputState>,
    sqlcipher_key: Entity<InputState>,
    ssh_host: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_username: Entity<InputState>,
    ssh_password: Entity<InputState>,
    ssh_key_path: Entity<InputState>,
    ssh_passphrase: Entity<InputState>,
    jump_host: Entity<InputState>,
    jump_port: Entity<InputState>,
    jump_username: Entity<InputState>,
    jump_password: Entity<InputState>,
    jump_key_path: Entity<InputState>,
    jump_passphrase: Entity<InputState>,
    tunnel_command: Entity<InputState>,
    tunnel_local_port: Entity<InputState>,
    tunnel_ready_timeout: Entity<InputState>,
    tls_ca_cert: Entity<InputState>,
    tls_client_cert: Entity<InputState>,
    tls_client_key: Entity<InputState>,
    /// Typed fallback for the repo picker (the GTK picker hides dot-directories).
    repo_path: Entity<InputState>,
    group: Entity<InputState>,
    tags: Entity<InputState>,
    agent_query_timeout: Entity<InputState>,
    aws_iam_region: Entity<InputState>,
    aws_iam_profile: Entity<InputState>,
    socks5_host: Entity<InputState>,
    socks5_port: Entity<InputState>,
}

/// What the dialog saves and tests through.
pub struct FormServices {
    pub store: Arc<ConnectionStore>,
    pub manager: Arc<ConnectionManager>,
    pub ssh: Arc<SshTunnelManager>,
    pub runtime: Handle,
    /// Known group names in sidebar order (the Group dropdown's choices).
    pub groups: Vec<String>,
}

impl Inputs {
    /// Every input of the form.
    fn all(&self) -> [Entity<InputState>; 34] {
        [
            self.name.clone(),
            self.host.clone(),
            self.port.clone(),
            self.username.clone(),
            self.password.clone(),
            self.database.clone(),
            self.file_path.clone(),
            self.sqlcipher_key.clone(),
            self.ssh_host.clone(),
            self.ssh_port.clone(),
            self.ssh_username.clone(),
            self.ssh_password.clone(),
            self.ssh_key_path.clone(),
            self.ssh_passphrase.clone(),
            self.jump_host.clone(),
            self.jump_port.clone(),
            self.jump_username.clone(),
            self.jump_password.clone(),
            self.jump_key_path.clone(),
            self.jump_passphrase.clone(),
            self.tunnel_command.clone(),
            self.tunnel_local_port.clone(),
            self.tunnel_ready_timeout.clone(),
            self.tls_ca_cert.clone(),
            self.tls_client_cert.clone(),
            self.tls_client_key.clone(),
            self.repo_path.clone(),
            self.group.clone(),
            self.tags.clone(),
            self.agent_query_timeout.clone(),
            self.aws_iam_region.clone(),
            self.aws_iam_profile.clone(),
            self.socks5_host.clone(),
            self.socks5_port.clone(),
        ]
    }
}

enum SaveError {
    Invalid(Vec<FieldError>),
    Store(String),
}

/// Where the dialog is: choosing the engine (New only) or filling the form.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Picker,
    Form,
}

struct ActiveOAuthFlow {
    seq: u64,
    handle: OAuthFlowHandle,
}

pub struct ConnectionFormView {
    /// Source of truth for the non-text fields; text fields are read from `inputs` on save.
    model: ConnectionForm,
    inputs: Inputs,
    /// Dynamic inputs for `EngineSpec::server_extra_fields`, keyed by field id.
    extra_inputs: BTreeMap<&'static str, Entity<InputState>>,
    /// Dynamic inputs for `CloudFormSpec::fields`, keyed by field id.
    cloud_inputs: BTreeMap<&'static str, Entity<InputState>>,
    errors: Vec<FieldError>,
    /// Save or picker failure shown above the buttons.
    status: Option<String>,
    saving: bool,
    /// `Some` when editing a saved connection.
    editing: Option<Editing>,
    store: Arc<ConnectionStore>,
    /// Test connection runs through it (never its cache).
    manager: Arc<ConnectionManager>,
    /// Trusts an unknown SSH host key from Test's "Trust & retry".
    ssh: Arc<SshTunnelManager>,
    runtime: Handle,
    groups: Vec<String>,
    /// "New group…" was picked: the Group text input replaces the dropdown.
    new_group: bool,
    /// Which Test run may still show its result.
    test: TestState,
    /// What the last Test showed; cleared by any edit.
    test_result: Option<TestResult>,
    /// Monotonic id for interactive browser OAuth runs.
    oauth_seq: u64,
    /// Active browser OAuth sign-in awaiting callback/exchange.
    oauth_flow: Option<ActiveOAuthFlow>,
    /// Last browser OAuth sign-in error displayed in the OAuth strip.
    oauth_error: Option<String>,
    pub(crate) step: Step,
    /// The step 2 tab shown.
    tab: FormTab,
    pub(crate) picker: Picker,
    /// The engine picker's search field.
    pub(crate) search: Entity<InputState>,
    /// General tab of a server engine: "Connect by URL" (else by Host).
    connect_by_url: bool,
    /// The URL field of "Connect by URL".
    url_input: Entity<InputState>,
    /// Why the URL field's text could not fill the form.
    url_error: Option<String>,
    /// Loaded reusable credential & SSH tunnel profiles (`profiles.json`).
    profiles: manta_drivers::profiles::ProfilesData,
    /// The dialog panel; it traps Tab.
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _dynamic_subscriptions: Vec<Subscription>,
}

impl Drop for ConnectionFormView {
    fn drop(&mut self) {
        if let Some(flow) = self.oauth_flow.take() {
            flow.handle.cancel();
        }
    }
}

impl EventEmitter<FormEvent> for ConnectionFormView {}

fn text_input(
    window: &mut Window,
    cx: &mut App,
    placeholder: impl Into<SharedString>,
    masked: bool,
    value: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let value = value.to_string();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .masked(masked)
            .default_value(value)
    })
}

impl ConnectionFormView {
    pub fn new(services: FormServices, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = ConnectionForm::new(EngineKind::ALL[0]);
        Self::with_model(model, None, services, window, cx)
    }

    /// The form for editing `cfg`, prefilled except for its secrets; `stored` says which
    /// secrets are saved for it (their fields show "(unchanged)").
    pub fn edit(
        services: FormServices,
        cfg: ConnectionConfig,
        stored: StoredSecrets,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = ConnectionForm::from_config(&cfg);
        let editing = Editing {
            original: cfg,
            stored,
            cleared: StoredSecrets::default(),
        };
        Self::with_model(model, Some(editing), services, window, cx)
    }

    fn with_model(
        model: ConnectionForm,
        editing: Option<Editing>,
        services: FormServices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let FormServices {
            store,
            manager,
            ssh,
            runtime,
            groups,
        } = services;
        let stored = editing.as_ref().map(|e| e.stored).unwrap_or_default();
        let mut secret = |which: Secret| {
            let placeholder = if which.is_set(&stored) {
                tr(UNCHANGED)
            } else {
                which.placeholder()
            };
            // The mTLS key field is a path, not the secret itself.
            let masked = !matches!(which, Secret::TlsClientKey);
            text_input(window, cx, placeholder, masked, "")
        };
        let (
            password,
            sqlcipher_key,
            ssh_password,
            ssh_passphrase,
            jump_password,
            jump_passphrase,
            tls_client_key,
        ) = (
            secret(Secret::Password),
            secret(Secret::SqlcipherKey),
            secret(Secret::SshPassword),
            secret(Secret::SshPassphrase),
            secret(Secret::JumpSshPassword),
            secret(Secret::JumpSshPassphrase),
            secret(Secret::TlsClientKey),
        );
        let repo = model
            .project_repo_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let inputs = Inputs {
            name: text_input(window, cx, tr("My database"), false, &model.name),
            host: text_input(window, cx, "localhost", false, &model.host),
            port: text_input(window, cx, tr("Port"), false, &model.port),
            username: text_input(window, cx, tr("Username"), false, &model.username),
            password,
            database: text_input(
                window,
                cx,
                tr("Default database (optional)"),
                false,
                &model.database,
            ),
            file_path: text_input(window, cx, "/path/to/database.db", false, &model.file_path),
            sqlcipher_key,
            ssh_host: text_input(window, cx, "bastion.example.com", false, &model.ssh_host),
            ssh_port: text_input(window, cx, "22", false, &model.ssh_port),
            ssh_username: text_input(window, cx, tr("SSH username"), false, &model.ssh_username),
            ssh_password,
            ssh_key_path: text_input(window, cx, "~/.ssh/id_ed25519", false, &model.ssh_key_path),
            ssh_passphrase,
            jump_host: text_input(window, cx, "jump.example.com", false, &model.jump_host),
            jump_port: text_input(window, cx, "22", false, &model.jump_port),
            jump_username: text_input(window, cx, tr("Jump username"), false, &model.jump_username),
            jump_password,
            jump_key_path: text_input(
                window,
                cx,
                "~/.ssh/id_ed25519",
                false,
                &model.jump_key_path,
            ),
            jump_passphrase,
            tunnel_command: text_input(
                window,
                cx,
                "kubectl port-forward svc/postgres {local_port}:5432",
                false,
                &model.tunnel_command,
            ),
            tunnel_local_port: text_input(
                window,
                cx,
                tr("Auto (uses {local_port})"),
                false,
                &model.tunnel_local_port,
            ),
            tunnel_ready_timeout: text_input(
                window,
                cx,
                "15",
                false,
                &model.tunnel_ready_timeout,
            ),
            tls_ca_cert: text_input(
                window,
                cx,
                tr("CA certificate path (optional)"),
                false,
                &model.tls_ca_cert_path,
            ),
            tls_client_cert: text_input(
                window,
                cx,
                tr("Client certificate path (mTLS)"),
                false,
                &model.tls_client_cert_path,
            ),
            tls_client_key,
            repo_path: text_input(window, cx, tr("/path/to/project (optional)"), false, &repo),
            group: text_input(window, cx, tr("e.g. Work, Client A"), false, &model.group),
            tags: text_input(
                window,
                cx,
                tr("comma-separated, e.g. billing, replica"),
                false,
                &model.tags,
            ),
            agent_query_timeout: text_input(window, cx, "30", false, &model.agent_query_timeout),
            aws_iam_region: text_input(
                window,
                cx,
                tr("us-east-1 (blank = password auth)"),
                false,
                &model.aws_iam_region,
            ),
            aws_iam_profile: text_input(
                window,
                cx,
                tr("AWS profile (optional)"),
                false,
                &model.aws_iam_profile,
            ),
            socks5_host: text_input(
                window,
                cx,
                tr("127.0.0.1 (blank = direct)"),
                false,
                &model.socks5_host,
            ),
            socks5_port: text_input(window, cx, "1080", false, &model.socks5_port),
        };
        let search = text_input(window, cx, tr("Search engines…"), false, "");
        let search_sub = cx.subscribe_in(&search, window, |this, search, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                let query = search.read(cx).value().to_string();
                this.picker.set_query(&query);
                cx.notify();
            }
        });
        let url_input = text_input(
            window,
            cx,
            url_placeholder_for(model.engine),
            false,
            "",
        );
        let step = if editing.is_some() {
            Step::Form
        } else {
            Step::Picker
        };
        // Any typed change makes a shown or running Test result stale.
        let url_sub = cx.subscribe_in(&url_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.url_changed(window, cx);
            }
        });
        let mut subscriptions = vec![search_sub, url_sub];
        for input in inputs.all() {
            subscriptions.push(cx.subscribe_in(&input, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.input_changed(cx);
                }
            }));
        }
        let profiles = manta_drivers::profiles::default_profiles_path()
            .as_deref()
            .map(manta_drivers::profiles::ProfilesData::load)
            .unwrap_or_default();
        let mut view = Self {
            model,
            inputs,
            extra_inputs: BTreeMap::new(),
            cloud_inputs: BTreeMap::new(),
            groups,
            new_group: false,
            errors: Vec::new(),
            status: None,
            saving: false,
            editing,
            store,
            manager,
            ssh,
            runtime,
            test: TestState::default(),
            test_result: None,
            oauth_seq: 0,
            oauth_flow: None,
            oauth_error: None,
            step,
            tab: FormTab::General,
            picker: Picker::default(),
            search,
            connect_by_url: false,
            url_input,
            url_error: None,
            profiles,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
            _dynamic_subscriptions: Vec::new(),
        };
        view.rebuild_engine_inputs(window, cx);
        view
    }

    /// Rebuilds the dynamic `extra_inputs` and `cloud_inputs` maps for `self.model.engine`.
    fn rebuild_engine_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.extra_inputs.clear();
        self.cloud_inputs.clear();
        self._dynamic_subscriptions.clear();

        let stored = self.editing.as_ref().map(|e| e.stored).unwrap_or_default();
        let cleared = self.editing.as_ref().map(|e| e.cleared).unwrap_or_default();
        let spec = self.model.engine.spec();
        self.show_port_placeholder(&self.model.clone(), window, cx);

        for ef in spec.server_extra_fields {
            let is_secret = ef.kind.is_secret();
            let (placeholder, value) = if is_secret {
                let is_stored = stored.has_field(ef.id) && !cleared.has_field(ef.id);
                (tr(if is_stored { UNCHANGED } else { ef.placeholder }), "")
            } else {
                (
                    tr(ef.placeholder),
                    self.model
                        .extra_fields
                        .get(ef.id)
                        .map(String::as_str)
                        .unwrap_or(""),
                )
            };
            let input = text_input(window, cx, placeholder, is_secret, value);
            self._dynamic_subscriptions.push(cx.subscribe_in(
                &input,
                window,
                |this, _, event, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.input_changed(cx);
                    }
                },
            ));
            self.extra_inputs.insert(ef.id, input);
        }

        if let ConnectionFormKind::Cloud(cloud) = spec.form_kind {
            if self.model.active_cloud_auth_mode(cloud).is_none()
                && let Some(default_mode) = cloud.default_auth_mode()
            {
                self.model.cloud_auth_mode = default_mode.id.to_string();
            }
            for cf in cloud.fields {
                let is_secret = cf.is_secret();
                let (placeholder, value) = if is_secret {
                    let is_stored = stored.has_field(cf.id) && !cleared.has_field(cf.id);
                    (tr(if is_stored { UNCHANGED } else { cf.placeholder }), "")
                } else {
                    (
                        tr(cf.placeholder),
                        self.model
                            .cloud_fields
                            .get(cf.id)
                            .map(String::as_str)
                            .unwrap_or(""),
                    )
                };
                let input = text_input(window, cx, placeholder, is_secret, value);
                self._dynamic_subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    |this, _, event, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.input_changed(cx);
                        }
                    },
                ));
                self.cloud_inputs.insert(cf.id, input);
            }
        }
    }

    /// Whether this is the edit form of connection `id`.
    pub fn edits(&self, id: &str) -> bool {
        self.editing.as_ref().is_some_and(|e| e.original.id == id)
    }

    /// Cancel, ✕ and Esc. An edit closing mid-save would be stored but never applied live,
    /// so they do nothing then.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.saving && self.editing.is_some() {
            return;
        }
        self.cancel_oauth_flow(cx);
        cx.emit(FormEvent::Cancelled);
    }

    /// What gets keyboard focus when the dialog opens.
    pub fn first_focus(&self, cx: &App) -> FocusHandle {
        match self.step {
            Step::Picker => self.search.focus_handle(cx),
            Step::Form => self.inputs.name.focus_handle(cx),
        }
    }

    /// Reclaims keyboard focus onto the dialog panel when focus leaves the active control.
    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// Next, Enter or a double-click in the picker: the form for the current tile. Typed
    /// values are kept; the port follows the engine as when switching engines.
    pub(crate) fn go_to_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.step != Step::Picker {
            return;
        }
        let Some(engine) = self.picker.current() else {
            return;
        };
        self.set_engine(engine, window, cx);
        self.step = Step::Form;
        self.tab = FormTab::General;
        self.inputs.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// The form changed: a shown or running Test result no longer applies.
    fn input_changed(&mut self, cx: &mut Context<Self>) {
        if self.test.running() || self.test_result.is_some() {
            self.test.invalidate();
            self.test_result = None;
        }
        cx.notify();
    }

    /// Test connection: validates like Save, then connects with the current values off the
    /// UI thread (edit mode: stored secrets merged with the edits) and shows the outcome.
    fn test_connection(&mut self, cx: &mut Context<Self>) {
        if self.saving || self.url_blocks() {
            return;
        }
        let form = self.collect(cx);
        let seq = self.test.start();
        self.test_result = None;
        self.status = None;
        let store = self.store.clone();
        let editing = self
            .editing
            .as_ref()
            .map(|e| (e.original.clone(), e.stored, e.cleared));
        // Reading the client key and the OS keyring both block.
        let prepare = self.runtime.spawn_blocking(move || match editing {
            None => form.to_config_and_secrets().map_err(Ok),
            Some((original, stored, cleared)) => {
                let (cfg, edits) = form
                    .to_config_and_edits_with_stored(&original, &stored, &cleared)
                    .map_err(Ok)?;
                let secrets = store.merged_secrets(&cfg, &edits).map_err(Err)?;
                Ok((cfg, secrets))
            }
        });
        let manager = self.manager.clone();
        let runtime = self.runtime.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = match prepare.await {
                Ok(Ok((cfg, secrets))) => {
                    let run = runtime.spawn(async move { manager.test(cfg, secrets).await });
                    Ok(test_result(&run.await.unwrap_or_else(|e| {
                        Err(manta_core::MantaError::Connection(trf!("test task failed: {err}", err = e)))
                    })))
                }
                Ok(Err(Ok(errors))) => Err(errors),
                // Not the error itself: it could quote a stored value.
                Ok(Err(Err(_))) => Ok(TestResult::Line(
                    ResultTone::Danger,
                    tr("Could not read the stored secrets.").into(),
                )),
                Err(e) => Ok(TestResult::Line(
                    ResultTone::Danger,
                    trf!("test task failed: {err}", err = e),
                )),
            };
            this.update(cx, |view, cx| {
                if !view.test.finish(seq) {
                    return;
                }
                match outcome {
                    Ok(result) => view.test_result = Some(result),
                    Err(errors) => view.show_errors(errors),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Trust & retry: records the SSH host key Test reported, then tests again.
    fn trust_and_retry(
        &mut self,
        host: String,
        port: u16,
        public_key_openssh: String,
        cx: &mut Context<Self>,
    ) {
        let ssh = self.ssh.clone();
        let job = self
            .runtime
            .spawn_blocking(move || ssh.trust_host_key(&host, port, &public_key_openssh));
        self.test_result = None;
        // Counts as a run: "Testing…" shows, and an edit meanwhile drops the outcome.
        let seq = self.test.start();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |view, cx| {
                if !view.test.finish(seq) {
                    return;
                }
                match result {
                    Ok(Ok(())) => view.test_connection(cx),
                    Ok(Err(e)) => {
                        view.test_result = Some(test_result(&Err(e)));
                    }
                    Err(e) => {
                        view.test_result = Some(TestResult::Line(
                            ResultTone::Danger,
                            trf!("Could not trust the host key: {err}", err = e),
                        ));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Shows validation `errors` (none clears them) and switches to the first tab holding one.
    fn show_errors(&mut self, errors: Vec<FieldError>) {
        if let Some(tab) = first_error_tab_for_engine(self.model.engine, &errors) {
            self.tab = tab;
        }
        self.errors = errors;
    }

    /// Connect by Host or by URL. Switching to URL fills the field from Host/Port/Database.
    fn set_connect_by_url(&mut self, by_url: bool, window: &mut Window, cx: &mut Context<Self>) {
        if by_url == self.connect_by_url {
            return;
        }
        self.connect_by_url = by_url;
        self.url_error = None;
        if by_url {
            let url = connection_url(&self.collect(cx)).unwrap_or_default();
            self.url_input
                .update(cx, |state, cx| state.set_value(url, window, cx));
            self.url_input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// The URL field changed (Connect by URL): fills Host/Port/Database, and Username and
    /// Password when the URL has them, or shows why it cannot.
    fn url_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connect_by_url {
            return;
        }
        let text = self.url_input.read(cx).value().to_string();
        if text.trim().is_empty() {
            self.url_error = None;
            cx.notify();
            return;
        }
        match parse_for_engine(&text, self.model.engine) {
            Ok(fill) => {
                self.url_error = None;
                let mut form = self.collect(cx);
                form.apply_url(&fill);
                // The URL is the whole server address: a part it leaves out is the default.
                form.port = fill
                    .port
                    .or(default_port(self.model.engine))
                    .map(|p| p.to_string())
                    .unwrap_or_default();
                form.database = fill.database.clone().unwrap_or_default();
                self.load_inputs(&form, window, cx);
                self.model.tls_enabled = form.tls_enabled;
                self.model.tunnel_mode = form.tunnel_mode;
                self.model.ssh_auth = form.ssh_auth;
                self.input_changed(cx);
            }
            Err(e) => {
                self.url_error = Some(e.to_string());
                cx.notify();
            }
        }
    }

    /// Connect by URL with a URL that does not parse: Save and Test wait for it to be fixed
    /// rather than use the fields' last good values.
    fn url_blocks(&self) -> bool {
        self.connect_by_url && self.url_error.is_some()
    }

    fn show_port_placeholder(&self, form: &ConnectionForm, window: &mut Window, cx: &mut App) {
        let placeholder = form.port_placeholder();
        self.inputs
            .port
            .update(cx, |state, cx| state.set_placeholder(placeholder, window, cx));
    }

    /// Writes the text fields a URL can fill from `form` into their inputs.
    fn load_inputs(&mut self, form: &ConnectionForm, window: &mut Window, cx: &mut Context<Self>) {
        self.show_port_placeholder(form, window, cx);
        let i = &self.inputs;
        for (input, value) in [
            (&i.host, &form.host),
            (&i.port, &form.port),
            (&i.username, &form.username),
            (&i.password, &form.password),
            (&i.database, &form.database),
            (&i.ssh_host, &form.ssh_host),
            (&i.ssh_port, &form.ssh_port),
            (&i.ssh_username, &form.ssh_username),
            (&i.ssh_password, &form.ssh_password),
            (&i.ssh_key_path, &form.ssh_key_path),
            (&i.ssh_passphrase, &form.ssh_passphrase),
        ] {
            if input.read(cx).value().as_ref() != value.as_str() {
                let value = value.clone();
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
        for id in REDIS_URL_FIELDS {
            if let (Some(input), Some(value)) =
                (self.extra_inputs.get(id), form.extra_fields.get(id))
                && input.read(cx).value().as_ref() != value.as_str()
            {
                let value = value.clone();
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
    }

    /// Back from the form to the picker (New only), with the form's engine current.
    fn back_to_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        self.cancel_oauth_flow(cx);
        self.picker.select(self.model.engine);
        self.step = Step::Picker;
        self.search.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Whether a save is in flight.
    pub fn is_saving(&self) -> bool {
        self.saving
    }

    /// Sets the Group field; `None` clears it.
    pub fn set_group(&mut self, group: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let group = group.unwrap_or_default();
        self.inputs
            .group
            .update(cx, |state, cx| state.set_value(group, window, cx));
        self.new_group = false;
        self.input_changed(cx);
    }

    /// The Group dropdown, or the text input once "New group…" was picked.
    fn group_field(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        if self.new_group {
            return self.field(p, tr("Group"), &self.inputs.group, None);
        }
        let current = self.inputs.group.read(cx).value().trim().to_string();
        let mut names = self.groups.clone();
        if !current.is_empty() && !names.iter().any(|g| g.to_lowercase() == current.to_lowercase()) {
            names.push(current.clone());
        }
        let label = if current.is_empty() {
            tr("None").to_string()
        } else {
            current.clone()
        };
        let this = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(field_label(tr("Group"), p))
            .child(
                div().flex().child(
                    outline_button("form-group", label, None)
                        .dropdown_caret(true)
                        .dropdown_menu(move |mut m, _, _| {
                            let pick = |this: WeakEntity<Self>, group: Option<String>| {
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    this.update(cx, |f, cx| f.set_group(group.clone(), window, cx))
                                        .ok();
                                }
                            };
                            m = m.item(
                                MenuItem::new(tr("None"))
                                    .checked(current.is_empty())
                                    .on_click(pick(this.clone(), None)),
                            );
                            for name in &names {
                                m = m.item(
                                    MenuItem::new(name.clone())
                                        .checked(name.to_lowercase() == current.to_lowercase())
                                        .on_click(pick(this.clone(), Some(name.clone()))),
                                );
                            }
                            let this = this.clone();
                            m.item(MenuItem::new(tr("New group…")).on_click(
                                move |_, window, cx| {
                                    this.update(cx, |f, cx| {
                                        f.new_group = true;
                                        f.inputs.group.update(cx, |state, cx| {
                                            state.set_value("", window, cx);
                                            state.set_placeholder(tr("New group name"), window, cx);
                                            state.focus(window, cx);
                                        });
                                        f.input_changed(cx);
                                    })
                                    .ok();
                                },
                            ))
                        }),
                ),
            )
    }

    /// Shows `status` above the buttons.
    pub fn set_status(&mut self, status: String, cx: &mut Context<Self>) {
        self.status = Some(status);
        cx.notify();
    }

    /// The Clear action of a stored secret: it is removed on save, and its field shows the
    /// normal placeholder again.
    fn clear_secret(&mut self, which: Secret, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        which.set(&mut editing.cleared);
        which.input(&self.inputs).update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.set_placeholder(which.placeholder(), window, cx);
        });
        self.input_changed(cx);
    }

    /// The model with the text fields filled from the inputs.
    fn collect(&self, cx: &App) -> ConnectionForm {
        let v = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let i = &self.inputs;
        let mut form = self.model.clone();
        form.name = v(&i.name);
        form.host = v(&i.host);
        form.port = v(&i.port);
        form.username = v(&i.username);
        form.password = v(&i.password);
        form.database = v(&i.database);
        form.file_path = v(&i.file_path);
        form.sqlcipher_key = v(&i.sqlcipher_key);
        form.ssh_host = v(&i.ssh_host);
        form.ssh_port = v(&i.ssh_port);
        form.ssh_username = v(&i.ssh_username);
        form.ssh_password = v(&i.ssh_password);
        form.ssh_key_path = v(&i.ssh_key_path);
        form.ssh_passphrase = v(&i.ssh_passphrase);
        form.jump_host = v(&i.jump_host);
        form.jump_port = v(&i.jump_port);
        form.jump_username = v(&i.jump_username);
        form.jump_password = v(&i.jump_password);
        form.jump_key_path = v(&i.jump_key_path);
        form.jump_passphrase = v(&i.jump_passphrase);
        form.tunnel_command = v(&i.tunnel_command);
        form.tunnel_local_port = v(&i.tunnel_local_port);
        form.tunnel_ready_timeout = v(&i.tunnel_ready_timeout);
        form.tls_ca_cert_path = v(&i.tls_ca_cert);
        form.tls_client_cert_path = v(&i.tls_client_cert);
        form.tls_client_key_path = v(&i.tls_client_key);
        let repo = v(&i.repo_path);
        form.project_repo_path = (!repo.trim().is_empty()).then(|| PathBuf::from(repo.trim()));
        form.group = v(&i.group);
        form.tags = v(&i.tags);
        form.agent_query_timeout = v(&i.agent_query_timeout);
        form.aws_iam_region = v(&i.aws_iam_region);
        form.aws_iam_profile = v(&i.aws_iam_profile);
        form.socks5_host = v(&i.socks5_host);
        form.socks5_port = v(&i.socks5_port);
        for (&id, input) in &self.extra_inputs {
            form.extra_fields.insert(id.to_string(), v(input));
        }
        for (&id, input) in &self.cloud_inputs {
            form.cloud_fields.insert(id.to_string(), v(input));
        }
        form
    }

    /// Switches engine; replaces the port when it is empty or still the old engine's default.
    fn set_engine(&mut self, engine: EngineKind, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_oauth_flow(cx);
        let mut form = self.collect(cx);
        form.switch_engine(engine);
        if form.port != self.inputs.port.read(cx).value().as_ref() {
            self.inputs
                .port
                .update(cx, |state, cx| state.set_value(form.port, window, cx));
        }
        self.model.engine = engine;
        self.model.extra_fields = form.extra_fields;
        self.model.cloud_fields = form.cloud_fields;
        self.model.cloud_auth_mode = form.cloud_auth_mode;
        self.model.oauth_tokens = form.oauth_tokens;
        self.oauth_error = None;
        self.rebuild_engine_inputs(window, cx);
        self.connect_by_url = false;
        self.url_error = None;
        self.url_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.set_placeholder(url_placeholder_for(engine), window, cx);
        });
        self.errors.clear();
        self.test.invalidate();
        self.test_result = None;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving || self.url_blocks() {
            return;
        }
        self.cancel_oauth_flow(cx);
        let form = self.collect(cx);
        self.status = None;
        let store = self.store.clone();
        // Reading the client key and the OS keyring both block.
        let job = match &self.editing {
            None => {
                let errors = form.validate();
                if !errors.is_empty() {
                    self.show_errors(errors);
                    cx.notify();
                    return;
                }
                self.runtime.spawn_blocking(move || {
                    let (cfg, secrets) =
                        form.to_config_and_secrets().map_err(SaveError::Invalid)?;
                    let cfg = store
                        .save(cfg, secrets)
                        .map_err(|e| SaveError::Store(e.to_string()))?;
                    Ok(FormEvent::Saved(cfg.id))
                })
            }
            // Validated with the stored secrets in mind, off the UI thread with the rest.
            Some(editing) => {
                self.errors.clear();
                let (old, stored, cleared) =
                    (editing.original.clone(), editing.stored, editing.cleared);
                self.runtime.spawn_blocking(move || {
                    let (cfg, edits) = form
                        .to_config_and_edits_with_stored(&old, &stored, &cleared)
                        .map_err(SaveError::Invalid)?;
                    let secrets_edited = edits.any_change();
                    let new = store
                        .update(cfg, edits)
                        .map_err(|e| SaveError::Store(e.to_string()))?;
                    Ok(FormEvent::Updated {
                        old: Box::new(old),
                        new: Box::new(new),
                        secrets_edited,
                    })
                })
            }
        };
        self.saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |view, cx| {
                view.saving = false;
                match result {
                    Ok(Ok(event)) => cx.emit(event),
                    Ok(Err(SaveError::Invalid(errors))) => view.show_errors(errors),
                    Ok(Err(SaveError::Store(msg))) => {
                        view.status = Some(trf!("Could not save: {err}", err = msg))
                    }
                    Err(e) => view.status = Some(trf!("Could not save: {err}", err = e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the platform picker; `apply` receives the chosen path.
    fn pick_path(
        &mut self,
        directories: bool,
        prompt: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut Self, PathBuf, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            this.update_in(cx, |view, window, cx| {
                match picked {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            apply(view, path, window, cx);
                            view.input_changed(cx);
                        }
                    }
                    Ok(Err(e)) => view.status = Some(trf!("File picker unavailable: {err}", err = e)),
                    // Cancelled.
                    Ok(Ok(None)) | Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The Clear action of a stored declarative secret: marked to remove on save, placeholder reset.
    fn clear_declarative_secret(
        &mut self,
        id: &'static str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = &mut self.editing else {
            return;
        };
        editing.cleared.set_field(id, true);
        if let Some(input) = self
            .cloud_inputs
            .get(id)
            .or_else(|| self.extra_inputs.get(id))
        {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.set_placeholder(placeholder, window, cx);
            });
        }
        self.input_changed(cx);
    }

    /// Reads a key or JSON credential file off the UI thread into a declarative secret input.
    fn pick_secret_file(
        &mut self,
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Select key or credential file").into()),
        });
        let runtime = self.runtime.clone();
        cx.spawn_in(window, async move |this, cx| {
            let picked = rx.await;
            let Some(path) = (match picked {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Err(e)) => {
                    this.update(cx, |view, cx| {
                        view.status = Some(trf!("File picker unavailable: {err}", err = e));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                Ok(Ok(None)) | Err(_) => return,
            }) else {
                return;
            };
            const MAX_SECRET_FILE_BYTES: u64 = 1024 * 1024;
            let contents = runtime
                .spawn_blocking(move || -> std::io::Result<String> {
                    use std::io::Read as _;
                    let meta = std::fs::metadata(&path)?;
                    if meta.len() > MAX_SECRET_FILE_BYTES {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            tr("Selected file exceeds the 1 MiB limit"),
                        ));
                    }
                    let file = std::fs::File::open(&path)?;
                    let mut buf = Vec::new();
                    file.take(MAX_SECRET_FILE_BYTES + 1).read_to_end(&mut buf)?;
                    if buf.len() as u64 > MAX_SECRET_FILE_BYTES {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            tr("Selected file exceeds the 1 MiB limit"),
                        ));
                    }
                    String::from_utf8(buf)
                        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
                })
                .await;
            this.update_in(cx, |view, window, cx| {
                match contents {
                    Ok(Ok(text)) => {
                        if let Some(input) = view
                            .cloud_inputs
                            .get(id)
                            .or_else(|| view.extra_inputs.get(id))
                        {
                            input.update(cx, |state, cx| state.set_value(text, window, cx));
                            view.input_changed(cx);
                        }
                    }
                    Ok(Err(e)) => view.status = Some(trf!("Could not read file: {err}", err = e)),
                    Err(e) => view.status = Some(trf!("Could not read file: {err}", err = e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Cancels any pending browser OAuth sign-in flow and releases its loopback listener.
    fn cancel_oauth_flow(&mut self, cx: &mut Context<Self>) {
        if let Some(flow) = self.oauth_flow.take() {
            flow.handle.cancel();
            cx.notify();
        }
    }

    /// Clears pending and persisted browser OAuth tokens (marking `oauth_*` for removal on save).
    fn sign_out_oauth(&mut self, cx: &mut Context<Self>) {
        self.cancel_oauth_flow(cx);
        self.model.oauth_tokens = None;
        self.oauth_error = None;
        if let Some(editing) = &mut self.editing {
            editing.cleared.oauth_access_token = true;
            editing.cleared.oauth_refresh_token = true;
        }
        self.input_changed(cx);
    }

    /// Switches the active cloud auth mode, cancels any active OAuth flow, and discards stale tokens.
    fn switch_cloud_auth_mode(&mut self, mode_id: &str, cx: &mut Context<Self>) {
        let changed = match &mut self.editing {
            Some(editing) => self.model.switch_cloud_auth_mode(
                mode_id,
                Some(&editing.stored),
                Some(&mut editing.cleared),
            ),
            None => self.model.switch_cloud_auth_mode(mode_id, None, None),
        };
        if !changed {
            return;
        }
        self.cancel_oauth_flow(cx);
        self.oauth_error = None;
        self.input_changed(cx);
    }

    /// Starts an interactive browser OAuth / ExternalBrowser SSO flow off the UI thread.
    fn start_oauth_flow(&mut self, cx: &mut Context<Self>) {
        if self.oauth_flow.is_some() || self.saving {
            return;
        }
        let form = self.collect(cx);
        self.oauth_error = None;
        self.oauth_seq += 1;
        let seq = self.oauth_seq;
        let handle = OAuthFlowHandle::new();
        self.oauth_flow = Some(ActiveOAuthFlow {
            seq,
            handle: handle.clone(),
        });
        let store = self.store.clone();
        let ssh = self.ssh.clone();
        let editing = self
            .editing
            .as_ref()
            .map(|e| (e.original.id.clone(), e.cleared.client_secret));
        let run = self.runtime.spawn(async move {
            let stored_client_secret = match editing {
                Some((id, false)) => {
                    let resolved = tokio::task::spawn_blocking(move || store.resolve_secrets(&id))
                        .await
                        .map_err(|e| MantaError::Auth(trf!("secret lookup failed: {err}", err = e)))??;
                    resolved.client_secret
                }
                _ => None,
            };
            let spec = form.engine.spec();
            let launch = form.build_oauth_launch_for_spec(spec, stored_client_secret.as_deref())?;
            let remote_host = launch.remote_host();
            let (http_cfg, http_secrets) = form.transport_for_oauth(spec);
            let http =
                MantaHttpClient::from_config(&http_cfg, &http_secrets, &remote_host, 443, ssh)
                    .await?;
            match launch {
                CloudOAuthLaunch::SnowflakeExternalBrowser(cfg) => {
                    let tokens =
                        run_snowflake_external_browser_flow(&http, &cfg, &handle).await?;
                    Ok(tokens.into_oauth_token_set())
                }
                CloudOAuthLaunch::Pkce(provider) => {
                    run_browser_pkce_flow(&http, &provider, &handle).await
                }
                CloudOAuthLaunch::DatabricksPkce {
                    workspace_host,
                    client_id,
                    client_secret,
                    redirect_port,
                } => {
                    let provider = OAuthProviderConfig::discover_databricks(
                        &http,
                        &workspace_host,
                        client_id.as_deref(),
                        client_secret.as_deref(),
                        redirect_port,
                    )
                    .await?;
                    run_browser_pkce_flow(&http, &provider, &handle).await
                }
            }
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = run.await;
            this.update(cx, |view, cx| {
                if !view.oauth_flow.as_ref().is_some_and(|f| f.seq == seq) {
                    return;
                }
                view.oauth_flow = None;
                match result {
                    Ok(Ok(tokens)) => {
                        view.model.oauth_tokens = Some(tokens);
                        view.oauth_error = None;
                        if let Some(editing) = &mut view.editing {
                            editing.cleared.oauth_access_token = false;
                            editing.cleared.oauth_refresh_token = false;
                        }
                        view.input_changed(cx);
                    }
                    Ok(Err(MantaError::Cancelled)) => {
                        cx.notify();
                    }
                    Ok(Err(e)) => {
                        view.oauth_error = Some(e.to_string());
                        cx.notify();
                    }
                    Err(e) => {
                        view.oauth_error = Some(trf!("Browser sign-in failed: {err}", err = e));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn error(&self, field: Field) -> Option<String> {
        self.errors
            .iter()
            .find(|e| e.field == field)
            .map(|e| e.message.clone())
    }

    fn field(
        &self,
        p: &Palette,
        label: &'static str,
        input: &Entity<InputState>,
        field: Option<Field>,
    ) -> Div {
        self.field_with(p, label, input, field, false)
    }

    /// [`Self::field`], optionally disabled (filled from the URL).
    fn field_with(
        &self,
        p: &Palette,
        label: &'static str,
        input: &Entity<InputState>,
        field: Option<Field>,
        disabled: bool,
    ) -> Div {
        let error = field.and_then(|f| self.error(f));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(field_label(label, p))
            .child(Input::new(input).manta_input(InputSize::Regular).disabled(disabled))
            .when_some(error, |d, msg| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(msg),
                )
            })
    }

    /// A secret field. When editing and a value is stored, a ghost Clear button marks it to
    /// be removed on save (and then hides itself).
    fn secret_field(
        &self,
        p: &Palette,
        label: &'static str,
        which: Secret,
        field: Option<Field>,
        cx: &mut Context<Self>,
    ) -> Div {
        let clearable = self
            .editing
            .as_ref()
            .is_some_and(|e| which.is_set(&e.stored) && !which.is_set(&e.cleared));
        let error = field.and_then(|f| self.error(f));
        self.render_secret_box(
            p,
            SecretBoxProps {
                label,
                clear_id: which.id(),
                input: which.input(&self.inputs),
                clearable,
                file_picker: false,
                help: None,
                error,
            },
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.clear_secret(which, window, cx)
            }),
            cx.listener(|_, _: &ClickEvent, _, _| {}),
        )
    }

    fn render_secret_box(
        &self,
        p: &Palette,
        props: SecretBoxProps<'_>,
        on_clear: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        on_pick: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Div {
        let SecretBoxProps {
            label,
            clear_id,
            input,
            clearable,
            file_picker,
            help,
            error,
        } = props;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(field_label(label, p))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(input).manta_input(InputSize::Regular)),
                    )
                    .when(file_picker, |d| {
                        d.child(
                            ghost_button(
                                SharedString::from(format!("pick-{clear_id}")),
                                tr("Browse…"),
                                Some(IconName::FolderOpen),
                            )
                            .on_click(on_pick),
                        )
                    })
                    .when(clearable, |d| {
                        d.child(
                            ghost_button(
                                SharedString::from(format!("clear-{clear_id}")),
                                tr("Clear"),
                                None,
                            )
                            .on_click(on_clear),
                        )
                    }),
            )
            .when_some(help, |d, msg| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(msg),
                )
            })
            .when_some(error, |d, msg| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(msg),
                )
            })
    }

    fn render_declarative_field(
        &self,
        p: &Palette,
        meta: DeclarativeFieldMeta,
        input: &Entity<InputState>,
        field: Field,
        cx: &mut Context<Self>,
    ) -> Div {
        let DeclarativeFieldMeta {
            id,
            label,
            placeholder,
            help,
            kind,
            file_picker,
        } = meta;
        let error = self.error(field);
        if kind.is_secret() {
            let clearable = self
                .editing
                .as_ref()
                .is_some_and(|e| e.stored.has_field(id) && !e.cleared.has_field(id));
            return self.render_secret_box(
                p,
                SecretBoxProps {
                    label,
                    clear_id: id,
                    input,
                    clearable,
                    file_picker,
                    help,
                    error,
                },
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.clear_declarative_secret(id, placeholder, window, cx)
                }),
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.pick_secret_file(id, window, cx)
                }),
            );
        }

        let input_for_browse = input.clone();
        let value = input.read(cx).value().to_string();
        let set_value = |value: &'static str| {
            let input = input.clone();
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                let mut form = this.collect(cx);
                form.choose(id, value);
                this.load_inputs(&form, window, cx);
                input.update(cx, |state, cx| state.set_value(value, window, cx));
                this.input_changed(cx);
            })
        };
        let control = match kind {
            CloudFieldKind::Select(values) => {
                let offered = self.model.offered_values(id, values);
                // An unoffered value selects nothing.
                let selected = |i: usize, v: &str| v == value || (value.is_empty() && i == 0);
                div().flex().child(segmented(p).children(offered.into_iter().enumerate().map(
                    |(i, (v, label))| {
                        segment(SharedString::from(format!("{id}-{v}")), selected(i, v), p)
                            .type_role(TypeRole::Body)
                            .tab_index(0)
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .focus_visible(|s| s.border_color(rgb(p.accent)))
                            .child(tr(label))
                            .on_click(set_value(v))
                    },
                )))
            }
            CloudFieldKind::Toggle => {
                div().child(
                    MantaSwitch::new(id)
                        .checked(value == "true")
                        .label(label)
                        .on_click(cx.listener({
                            let input = input.clone();
                            move |this, checked: &bool, window, cx| {
                                let value = if *checked { "true" } else { "false" };
                                input.update(cx, |state, cx| state.set_value(value, window, cx));
                                this.input_changed(cx);
                            }
                        })),
                )
            }
            CloudFieldKind::Text
            | CloudFieldKind::Secret
            | CloudFieldKind::MultilineSecret
            | CloudFieldKind::FilePath
            | CloudFieldKind::Port
            | CloudFieldKind::Integer => {
                div().flex_1().min_w_0().child(Input::new(input).manta_input(InputSize::Regular))
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(kind != CloudFieldKind::Toggle, |d| d.child(field_label(label, p)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(control)
                    .when(file_picker, |d| {
                        let target = input_for_browse.clone();
                        d.child(
                            ghost_button(
                                SharedString::from(format!("browse-{id}")),
                                tr("Browse…"),
                                Some(IconName::FolderOpen),
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                let target = target.clone();
                                this.pick_path(
                                    false,
                                    tr("Select file"),
                                    window,
                                    cx,
                                    move |_, path, window, cx| {
                                        let path = path.display().to_string();
                                        target.update(cx, |state, cx| {
                                            state.set_value(path, window, cx)
                                        });
                                    },
                                );
                            })),
                        )
                    }),
            )
            .when_some(help, |d, msg| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(msg),
                )
            })
            .when_some(error, |d, msg| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(msg),
                )
            })
    }

    /// Environment as one joined control: each part is a coloured dot and its label.
    fn render_env_picker(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        segmented(&p).children([EnvTag::Local, EnvTag::Staging, EnvTag::Prod].map(|tag| {
            segment(
                SharedString::from(format!("env-{tag:?}")),
                tag == self.model.env_tag,
                &p,
            )
            .child(env_dot(tag, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.model.env_tag = tag;
                this.input_changed(cx);
            }))
        }))
    }

    /// Name and Environment on one row.
    fn render_name_row(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        div()
            .flex()
            .items_start()
            .gap_3()
            .child(
                self.field(&p, tr("Name"), &self.inputs.name, Some(Field::Name))
                    .flex_1()
                    .min_w_0(),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label(tr("Environment"), &p))
                    .child(self.render_env_picker(cx)),
            )
    }

    /// Group, Tags, and Pin to Favorites controls shared by Server and File General tabs.
    fn render_org_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        div()
            .flex()
            .flex_col()
            .gap_2p5()
            .pt_2()
            .border_t_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        self.group_field(&p, cx)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        self.field(&p, tr("Tags"), &self.inputs.tags, None)
                            .flex_1()
                            .min_w_0(),
                    ),
            )
            .child(
                MantaSwitch::new("pin-favorite")
                    .checked(self.model.favorite)
                    .label(tr("Pin to Favorites"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.favorite = *checked;
                        this.input_changed(cx);
                    })),
            )
    }

    fn render_file_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let features = self.model.engine.spec().features;
        let remote_file = features.supports_ssh_tunnel
            && (self.model.tunnel_mode == TunnelMode::Ssh
                || self.model.ssh_profile_id.is_some());
        let file_label = if remote_file {
            tr("Remote database file")
        } else {
            tr("Database file")
        };
        tab_body()
            .child(self.render_name_row(cx))
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(
                        self.field(
                            &p,
                            file_label,
                            &self.inputs.file_path,
                            Some(Field::FilePath),
                        )
                        .flex_1(),
                    )
                    .when(!remote_file, |d| {
                        d.child(
                            ghost_button("browse-file", tr("Browse…"), Some(IconName::FolderOpen))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.pick_path(
                                        false,
                                        tr("Select database file"),
                                        window,
                                        cx,
                                        |view, path, window, cx| {
                                            let path = path.display().to_string();
                                            view.inputs.file_path.update(cx, |state, cx| {
                                                state.set_value(path, window, cx)
                                            });
                                        },
                                    )
                                })),
                        )
                    }),
            )
            .when(remote_file, |d| {
                d.child(
                    div()
                        .px_2p5()
                        .py_1p5()
                        .corner_sm()
                        .bg(with_alpha(p.accent, 0.10))
                        .border_1()
                        .border_color(with_alpha(p.accent, 0.30))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.text))
                        .child(tr("Remote database over SSH: downloads a local working copy on connect and uploads writes atomically.")),
                )
            })
            .when(features.supports_file_encryption, |d| {
                d.child(self.secret_field(&p, tr("SQLCipher key"), Secret::SqlcipherKey, None, cx))
            })
            .child(self.render_org_section(cx))
    }

    fn render_server_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let by_url = self.connect_by_url;
        let form = self.collect(cx);
        let extra_fields = self.model.engine.spec().server_extra_fields.iter();
        let (shown, hidden): (Vec<_>, Vec<_>) =
            extra_fields.partition(|field| form.shows_extra_field(field));
        let notice = |color: u32, text: String| {
            div().type_role(TypeRole::Secondary).text_color(rgb(color)).child(text)
        };
        let preview = (!by_url).then(|| connection_url(&form)).flatten();
        let (host, port) = form.address_labels();
        tab_body()
            .child(self.render_name_row(cx))
            .children(form.topology_notice().map(|text| notice(p.warning, text)))
            .children(
                hidden
                    .iter()
                    .filter_map(|field: &&ExtraFieldSpec| self.error(Field::ExtraField(field.id)))
                    .map(|error| notice(p.danger, error)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(field_label(tr("Connect by"), &p))
                    .child(segmented(&p).children([(mark("Host"), false), ("URL", true)].map(
                        |(label, url)| {
                            segment(
                                SharedString::from(format!("connect-by-{label}")),
                                by_url == url,
                                &p,
                            )
                            .type_role(TypeRole::Body)
                            .child(tr(label))
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.set_connect_by_url(url, window, cx)
                                },
                            ))
                        },
                    ))),
            )
            .when(by_url, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(field_label("URL", &p))
                        .child(Input::new(&self.url_input).manta_input(InputSize::Regular))
                        .when_some(self.url_error.clone(), |d, msg| {
                            d.child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.danger))
                                    .child(msg),
                            )
                        }),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        self.field_with(&p, host, &self.inputs.host, Some(Field::Host), by_url)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        self.field_with(&p, port, &self.inputs.port, Some(Field::Port), by_url)
                            .w(px(96.)),
                    ),
            )
            .child(self.field_with(
                &p,
                tr("Database"),
                &self.inputs.database,
                Some(Field::Database),
                by_url,
            ))
            .when_some(preview, |d, url| {
                d.child(
                    div()
                        .flex()
                        .gap_2()
                        .type_role(TypeRole::Secondary)
                        .child(div().text_color(rgb(p.muted)).child("URL"))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(rgb(p.muted))
                                .child(url),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        self.field(&p, tr("Username"), &self.inputs.username, None)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        self.secret_field(&p, tr("Password"), Secret::Password, None, cx)
                            .flex_1()
                            .min_w_0(),
                    ),
            )
            .when(!self.profiles.credential_profiles.is_empty(), |d| {
                let selected_cred = self.model.credential_profile_id.clone();
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(field_label(tr("Credential Profile (overrides password)"), &p))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .child(
                                    ghost_button("form-cred-none", tr("None"), None)
                                        .selected(selected_cred.is_none())
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.model.credential_profile_id = None;
                                            this.input_changed(cx);
                                        })),
                                )
                                .children(self.profiles.credential_profiles.iter().enumerate().map(
                                    |(idx, prof)| {
                                        let id = prof.id.clone();
                                        let active =
                                            selected_cred.as_deref() == Some(prof.id.as_str());
                                        ghost_button(
                                            SharedString::from(format!("form-cred-{idx}")),
                                            prof.name.clone(),
                                            None,
                                        )
                                        .selected(active)
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.model.credential_profile_id = Some(id.clone());
                                            this.input_changed(cx);
                                        }))
                                    },
                                )),
                        ),
                )
            })
            .when(self.profiles.credential_profiles.is_empty(), |d| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("Credential Profiles: none saved yet (manage in Hub → Tools → Profiles…)")),
                )
            })
            .when(self.model.engine.spec().features.supports_aws_iam, |d| {
                    d.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                self.field(
                                    &p,
                                    tr("AWS IAM Region (optional)"),
                                    &self.inputs.aws_iam_region,
                                    None,
                                )
                                .flex_1()
                                .min_w_0(),
                            )
                            .child(
                                self.field(&p, tr("AWS Profile"), &self.inputs.aws_iam_profile, None)
                                    .flex_1()
                                    .min_w_0(),
                            ),
                    )
                },
            )
            .children(shown.into_iter().filter_map(|ef| {
                let input = self.extra_inputs.get(ef.id)?;
                Some(self.render_declarative_field(
                    &p,
                    ef.into(),
                    input,
                    Field::ExtraField(ef.id),
                    cx,
                ))
            }))
            .child(self.render_org_section(cx))
    }

    fn render_cloud_section(&self, cloud: &'static CloudFormSpec, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let active_mode = self.model.active_cloud_auth_mode(cloud);
        let active_mode_id = active_mode.map(|m| m.id).unwrap_or("");
        let uses_oauth = active_mode.is_some_and(|m| m.uses_interactive_oauth);

        let mut body = tab_body().child(self.render_name_row(cx));

        if !cloud.auth_modes.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label(tr("Authentication"), &p))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(cloud.auth_modes.iter().map(|mode| {
                                let mode_id = mode.id;
                                ghost_button(
                                    SharedString::from(format!("cloud-auth-{mode_id}")),
                                    tr(mode.label),
                                    None,
                                )
                                .selected(mode_id == active_mode_id)
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        this.switch_cloud_auth_mode(mode_id, cx);
                                    },
                                ))
                            })),
                    )
                    .when_some(active_mode.and_then(|m| m.description).map(tr), |d, desc| {
                        d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(desc),
                        )
                    }),
            );
        }

        for cf in cloud.fields {
            if !self.model.is_cloud_field_visible(cloud, cf.id) {
                continue;
            }
            if let Some(input) = self.cloud_inputs.get(cf.id) {
                body = body.child(self.render_declarative_field(
                    &p,
                    cf.into(),
                    input,
                    Field::CloudField(cf.id),
                    cx,
                ));
            }
        }

        if uses_oauth {
            body = body.child(self.render_oauth_strip(&p, cx));
        }

        body.child(self.render_org_section(cx))
    }

    fn render_oauth_strip(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let in_progress = self.oauth_flow.is_some();
        let stored = self.editing.as_ref().map(|e| e.stored).unwrap_or_default();
        let cleared = self.editing.as_ref().map(|e| e.cleared).unwrap_or_default();
        let status = self.model.oauth_status(&stored, &cleared);
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        let status_label = format_oauth_status_pill(&status, in_progress, now_unix);
        let (pill_fg, pill_bg) = if in_progress {
            (p.accent, composite(p.accent, ACCESS_PILL_ALPHA, p.panel))
        } else {
            match &status {
                OAuthUiStatus::NotSignedIn => {
                    (p.muted, composite(p.muted, ACCESS_PILL_ALPHA, p.panel))
                }
                OAuthUiStatus::SignedIn { expires_at } => {
                    let fg = if expires_at.is_some_and(|ts| ts <= now_unix) {
                        p.warning
                    } else {
                        p.success
                    };
                    (fg, composite(fg, ACCESS_PILL_ALPHA, p.panel))
                }
            }
        };
        let signed_in = !matches!(status, OAuthUiStatus::NotSignedIn);

        div()
            .flex()
            .flex_col()
            .gap_2()
            .p_2p5()
            .corner_md()
            .border_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(field_label(tr("Browser OAuth session"), p))
                    .child(pill(status_label, None, pill_fg, rgb(pill_bg)).flex_none()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!in_progress, |d| {
                        d.child(
                            outline_button("oauth-sign-in", tr("Sign in with Browser"), None)
                                .disabled(self.saving)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.start_oauth_flow(cx)
                                })),
                        )
                        .when(signed_in, |d| {
                            d.child(
                                ghost_button("oauth-sign-out", tr("Sign out"), None)
                                    .disabled(self.saving)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.sign_out_oauth(cx)
                                    })),
                            )
                        })
                    })
                    .when(in_progress, |d| {
                        d.child(
                            ghost_button("oauth-cancel", tr("Cancel"), None).on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| this.cancel_oauth_flow(cx),
                            )),
                        )
                    }),
            )
            .when_some(self.oauth_error.clone(), |d, err| {
                d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.danger))
                        .child(err),
                )
            })
    }

    fn render_ssh_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let mode = self.model.tunnel_mode;
        let ssh_auth = self.model.ssh_auth;
        let jump_enabled = self.model.jump_enabled;
        let jump_auth = self.model.jump_auth;
        tab_body()
            .child(
                div().flex().child(
                    segmented(&p).children(
                        [
                            (mark("Off"), TunnelMode::Off),
                            ("SSH", TunnelMode::Ssh),
                            (mark("Command"), TunnelMode::Command),
                        ]
                        .map(|(label, m)| {
                            segment(
                                SharedString::from(format!("tunnel-mode-{label}")),
                                mode == m,
                                &p,
                            )
                            .type_role(TypeRole::Body)
                            .child(tr(label))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.model.tunnel_mode = m;
                                this.input_changed(cx);
                            }))
                        }),
                    ),
                ),
            )
            .when(mode == TunnelMode::Off, |d| {
                let selected_ssh = self.model.ssh_profile_id.clone();
                d.when(!self.profiles.ssh_profiles.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label(tr("Reusable SSH Tunnel Profile"), &p))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(
                                        ghost_button("form-ssh-prof-none", tr("None"), None)
                                            .selected(selected_ssh.is_none())
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.model.ssh_profile_id = None;
                                                this.input_changed(cx);
                                            })),
                                    )
                                    .children(self.profiles.ssh_profiles.iter().enumerate().map(
                                        |(idx, prof)| {
                                            let id = prof.id.clone();
                                            let active =
                                                selected_ssh.as_deref() == Some(prof.id.as_str());
                                            ghost_button(
                                                SharedString::from(format!("form-ssh-prof-{idx}")),
                                                prof.name.clone(),
                                                None,
                                            )
                                            .selected(active)
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    this.model.ssh_profile_id = Some(id.clone());
                                                    this.input_changed(cx);
                                                },
                                            ))
                                        },
                                    )),
                            ),
                    )
                })
                .when(self.profiles.ssh_profiles.is_empty(), |d| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("SSH Tunnel Profiles: none saved yet (manage in Hub → Tools → Profiles…)")),
                    )
                })
                .when(selected_ssh.is_none(), |d| {
                    d.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                self.field(
                                    &p,
                                    tr("SOCKS5 Proxy Host (optional)"),
                                    &self.inputs.socks5_host,
                                    None,
                                )
                                .flex_1()
                                .min_w_0(),
                            )
                            .child(
                                self.field(&p, tr("SOCKS5 Port"), &self.inputs.socks5_port, None)
                                    .w(px(96.)),
                            ),
                    )
                })
            })
            .when(mode == TunnelMode::Ssh, |d| {
                d.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            self.field(&p, tr("SSH host"), &self.inputs.ssh_host, Some(Field::SshHost))
                                .flex_1(),
                        )
                        .child(
                            self.field(&p, tr("Port"), &self.inputs.ssh_port, Some(Field::SshPort))
                                .w(px(96.)),
                        ),
                )
                .child(self.field(
                    &p,
                    tr("SSH username"),
                    &self.inputs.ssh_username,
                    Some(Field::SshUsername),
                ))
                .child(
                    div().flex().child(
                        segmented(&p).children(
                            [
                                (mark("Password"), SshAuth::Password),
                                (mark("Private key"), SshAuth::PrivateKey),
                                (mark("SSH Agent"), SshAuth::Agent),
                            ]
                            .map(|(label, auth)| {
                                segment(
                                    SharedString::from(format!("ssh-auth-{label}")),
                                    ssh_auth == auth,
                                    &p,
                                )
                                .type_role(TypeRole::Body)
                                .child(tr(label))
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        this.model.ssh_auth = auth;
                                        this.input_changed(cx);
                                    },
                                ))
                            }),
                        ),
                    ),
                )
                .when(ssh_auth == SshAuth::Password, |d| {
                    d.child(self.secret_field(&p, tr("SSH password"), Secret::SshPassword, None, cx))
                })
                .when(ssh_auth == SshAuth::PrivateKey, |d| {
                    d.child(self.field(
                        &p,
                        tr("Private key path"),
                        &self.inputs.ssh_key_path,
                        Some(Field::SshKeyPath),
                    ))
                    .child(self.secret_field(
                        &p,
                        tr("Key passphrase"),
                        Secret::SshPassphrase,
                        None,
                        cx,
                    ))
                })
                .when(ssh_auth == SshAuth::Agent, |d| {
                    d.child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Authenticates using keys loaded in your local ssh-agent.")),
                    )
                })
                .child(
                    div()
                        .pt_2()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .child(
                            MantaSwitch::new("ssh-jump-enabled")
                                .checked(jump_enabled)
                                .label(tr("Connect via jump host (bastion)"))
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.model.jump_enabled = *checked;
                                    this.input_changed(cx);
                                })),
                        ),
                )
                .when(jump_enabled, |d| {
                    d.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                self.field(
                                    &p,
                                    tr("Jump host"),
                                    &self.inputs.jump_host,
                                    Some(Field::JumpHost),
                                )
                                .flex_1(),
                            )
                            .child(
                                self.field(
                                    &p,
                                    tr("Port"),
                                    &self.inputs.jump_port,
                                    Some(Field::JumpPort),
                                )
                                .w(px(96.)),
                            ),
                    )
                    .child(self.field(
                        &p,
                        tr("Jump username"),
                        &self.inputs.jump_username,
                        Some(Field::JumpUsername),
                    ))
                    .child(
                        div().flex().child(
                            segmented(&p).children(
                                [
                                    (mark("Password"), SshAuth::Password),
                                    (mark("Private key"), SshAuth::PrivateKey),
                                    (mark("SSH Agent"), SshAuth::Agent),
                                ]
                                .map(|(label, auth)| {
                                    segment(
                                        SharedString::from(format!("jump-auth-{label}")),
                                        jump_auth == auth,
                                        &p,
                                    )
                                    .type_role(TypeRole::Body)
                                    .child(tr(label))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _, cx| {
                                            this.model.jump_auth = auth;
                                            this.input_changed(cx);
                                        },
                                    ))
                                }),
                            ),
                        ),
                    )
                    .when(jump_auth == SshAuth::Password, |d| {
                        d.child(self.secret_field(
                            &p,
                            tr("Jump password"),
                            Secret::JumpSshPassword,
                            None,
                            cx,
                        ))
                    })
                    .when(jump_auth == SshAuth::PrivateKey, |d| {
                        d.child(self.field(
                            &p,
                            tr("Jump private key path"),
                            &self.inputs.jump_key_path,
                            Some(Field::JumpKeyPath),
                        ))
                        .child(self.secret_field(
                            &p,
                            tr("Jump key passphrase"),
                            Secret::JumpSshPassphrase,
                            None,
                            cx,
                        ))
                    })
                    .when(jump_auth == SshAuth::Agent, |d| {
                        d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("Uses keys loaded in your local ssh-agent for the jump host.")),
                        )
                    })
                })
            })
            .when(mode == TunnelMode::Command, |d| {
                d.child(self.field(
                    &p,
                    tr("Tunnel command"),
                    &self.inputs.tunnel_command,
                    Some(Field::TunnelCommand),
                ))
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(
                            tr("Runs locally before connecting. Supports {local_port}, {remote_host}, {remote_port} placeholders and MANTA_* env vars."),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            self.field(
                                &p,
                                tr("Fixed local port (optional)"),
                                &self.inputs.tunnel_local_port,
                                Some(Field::TunnelLocalPort),
                            )
                            .flex_1(),
                        )
                        .child(
                            self.field(
                                &p,
                                tr("Ready timeout (s)"),
                                &self.inputs.tunnel_ready_timeout,
                                Some(Field::TunnelReadyTimeout),
                            )
                            .w(px(140.)),
                        ),
                )
            })
    }

    fn render_tls_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let enabled = self.model.tls_enabled;
        tab_body()
            .child(
                MantaSwitch::new("tls-enabled")
                    .checked(enabled)
                    .label(tr("Encrypt with TLS"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.tls_enabled = *checked;
                        this.input_changed(cx);
                    })),
            )
            .when(enabled, |d| {
                d.child(self.field(&p, tr("CA certificate"), &self.inputs.tls_ca_cert, None))
                    .child(self.field(
                        &p,
                        tr("Client certificate"),
                        &self.inputs.tls_client_cert,
                        Some(Field::TlsClientCert),
                    ))
                    .child(self.secret_field(
                        &p,
                        tr("Client key"),
                        Secret::TlsClientKey,
                        Some(Field::TlsClientKey),
                        cx,
                    ))
                    .child(
                        MantaSwitch::new("tls-accept-invalid")
                            .checked(self.model.tls_accept_invalid_certs)
                            .label(tr("Accept invalid server certificates (insecure)"))
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.model.tls_accept_invalid_certs = *checked;
                                this.input_changed(cx);
                            })),
                    )
            })
    }

    fn render_workspace_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let has_repo = !self.inputs.repo_path.read(cx).value().trim().is_empty();
        let mode = self.model.access_mode;
        tab_body()
            .child(field_label(tr("Project repo path"), &p))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.inputs.repo_path).manta_input(InputSize::Regular),
                        ),
                    )
                    .child(
                        ghost_button("pick-repo", tr("Choose…"), Some(IconName::FolderOpen)).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.pick_path(
                                    true,
                                    tr("Select project repository"),
                                    window,
                                    cx,
                                    |view, path, window, cx| {
                                        let path = path.display().to_string();
                                        view.inputs.repo_path.update(cx, |state, cx| {
                                            state.set_value(path, window, cx)
                                        });
                                    },
                                )
                            }),
                        ),
                    )
                    .when(has_repo, |d| {
                        d.child(
                            ghost_button("clear-repo", tr("Clear"), None).on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.inputs
                                        .repo_path
                                        .update(cx, |state, cx| state.set_value("", window, cx));
                                    this.input_changed(cx);
                                },
                            )),
                        )
                    }),
            )
            .child(
                MantaSwitch::new("read-only")
                    .checked(mode == AccessMode::ReadOnly)
                    .label(tr("Read-only"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.access_mode = if *checked {
                            AccessMode::ReadOnly
                        } else {
                            AccessMode::ApprovalRequired
                        };
                        this.input_changed(cx);
                    })),
            )
            .child(
                MantaSwitch::new("auto-approve")
                    .checked(mode == AccessMode::AutoApprove)
                    .label(tr("Auto-approve AI writes"))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.access_mode = if *checked {
                            AccessMode::AutoApprove
                        } else {
                            AccessMode::ApprovalRequired
                        };
                        this.input_changed(cx);
                    })),
            )
            .child(
                self.field(
                    &p,
                    tr("Agent query timeout (seconds)"),
                    &self.inputs.agent_query_timeout,
                    Some(Field::AgentQueryTimeout),
                )
                .w(px(220.))
                .child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("0 = no limit")),
                ),
            )
            .when(self.model.shows_prod_warning(), |d| {
                // Too long for one line: the text gets its own shrinkable box so it wraps
                // inside the tinted card instead of running past its edge.
                d.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_1p5()
                        .px_2p5()
                        .py_1p5()
                        .corner_md()
                        .bg(rgb(composite(p.warning, ACCESS_PILL_ALPHA, p.panel)))
                        .text_color(rgb(p.warning))
                        .type_role(TypeRole::Secondary)
                        .child(Icon::new(IconName::TriangleAlert).size_3().mt(px(2.)))
                        .child(div().flex_1().min_w_0().child(
                            tr("Warning: this is a prod connection. AI agents will be able to write to it without asking for approval."),
                        )),
                )
            })
    }
}

impl ConnectionFormView {
    /// The footer's message: a save or picker failure, else the last Test result.
    fn render_footer_note(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let note = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_1()
            .min_w_0()
            .type_role(TypeRole::Secondary);
        if let Some(status) = self.status.clone() {
            return note.child(div().truncate().text_color(rgb(p.danger)).child(status));
        }
        if self.test.running() {
            return note.child(div().text_color(rgb(p.muted)).child(tr("Testing…")));
        }
        match self.test_result.clone() {
            None => note,
            Some(TestResult::Line(tone, text)) => {
                let color = match tone {
                    ResultTone::Success => p.success,
                    ResultTone::Warning => p.warning,
                    ResultTone::Danger => p.danger,
                };
                note.child(
                    div()
                        .id("test-result")
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(color))
                        .child(text.lines().next().unwrap_or_default().to_string())
                        .tooltip(move |window, cx| {
                            tooltip_sized(Tooltip::new(text.clone())).build(window, cx)
                        }),
                )
            }
            Some(TestResult::HostKey {
                host,
                port,
                fingerprint,
                public_key_openssh,
            }) => note
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(p.warning))
                        .child(trf!("Unknown SSH host key {host}:{port} ({fingerprint})", host = host, port = port, fingerprint = fingerprint)),
                )
                .child(
                    ghost_button("trust-host-key", tr("Trust & retry"), None).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.trust_and_retry(host.clone(), port, public_key_openssh.clone(), cx)
                        },
                    )),
                ),
        }
    }
}

/// A joined row of choices (see [`segment`]).
fn segmented(p: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .h(ui_rem(28.))
        .p(px(2.))
        .gap(px(2.))
        .corner_md()
        .border_1()
        .border_color(rgb(p.border))
}

/// One choice of a [`segmented`] row; the selected one is tinted with the accent.
fn segment(id: SharedString, selected: bool, p: &Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .px_2p5()
        // Inset and rounded so the fill never covers the track's border or corners.
        .corner_sm()
        .cursor_pointer()
        .when(selected, |d| {
            d.bg(rgb(composite(p.accent, 0.22, p.popover)))
                .text_color(rgb(p.text))
        })
        .when(!selected, |d| {
            d.text_color(rgb(p.muted)).hover(|s| s.bg(rgb(p.hover)))
        })
}

/// The fields of one tab.
fn tab_body() -> Div {
    div().flex().flex_col().gap_3()
}

/// A field's label: readable text colour, a little heavier than body text.
fn field_label(label: &'static str, p: &Palette) -> Div {
    div()
        .type_role(TypeRole::Body)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(p.text))
        .child(label)
}

impl ConnectionFormView {
    /// Step 2: the tab bar, the selected tab's fields and the footer.
    fn render_form_parts(
        &mut self,
        delete_id: Option<String>,
        edit_saving: bool,
        save_label: &'static str,
        cx: &mut Context<Self>,
    ) -> (TabBar, Div, AnyElement, Div) {
        let p = palette(cx);
        let tabs = tabs_for_engine(self.model.engine);
        let tab = if tabs.contains(&self.tab) {
            self.tab
        } else {
            FormTab::General
        };
        let collected = self.collect(cx);
        let tab_bar = TabBar::new("connection-tabs")
            .underline()
            .small()
            .px_4()
            .selected_index(tabs.iter().position(|t| *t == tab).unwrap_or(0))
            .children(tabs.iter().map(|&t| {
                let dot = match tab_marker(&collected, &self.errors, t) {
                    TabMarker::None => None,
                    TabMarker::On => Some(p.accent),
                    TabMarker::Error => Some(p.danger),
                };
                Tab::new().label(t.label()).when_some(dot, |tab, color| {
                    tab.suffix(div().size(px(6.)).rounded_full().bg(rgb(color)))
                })
            }))
            .on_click(cx.listener(move |this, index: &usize, _, cx| {
                if let Some(&t) = tabs.get(*index) {
                    this.tab = t;
                    cx.notify();
                }
            }));
        let body = match (tab, self.model.engine.spec().form_kind) {
            (FormTab::General, ConnectionFormKind::File) => self.render_file_section(cx),
            (FormTab::General, ConnectionFormKind::Server) => self.render_server_section(cx),
            (FormTab::General, ConnectionFormKind::Cloud(cloud)) => {
                self.render_cloud_section(cloud, cx)
            }
            (FormTab::Ssh, _) => self.render_ssh_section(cx),
            (FormTab::Tls, _) => self.render_tls_section(cx),
            (FormTab::Safety, _) => self.render_workspace_section(cx),
        };
        let footer_left = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_1()
            .min_w_0()
            .when_some(delete_id, |d, id| {
                d.child(
                    danger_button("delete-connection", tr("Delete"), None)
                        .size(ButtonSize::Dialog)
                        .disabled(edit_saving)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(FormEvent::DeleteRequested(id.clone()))
                        })),
                )
            })
            .child(
                ghost_button("test-connection", tr("Test connection"), None)
                    .size(ButtonSize::Dialog)
                    .loading(self.test.running())
                    .disabled(self.saving || self.url_blocks())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.test_connection(cx))),
            )
            .child(self.render_footer_note(cx))
            .into_any_element();
        let footer_right = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                ghost_button("cancel-connection", tr("Cancel"), None)
                    .size(ButtonSize::Dialog)
                    .disabled(edit_saving)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel(cx))),
            )
            .child(
                primary_button("save-connection", save_label, None)
                    .size(ButtonSize::Dialog)
                    .loading(self.saving)
                    .disabled(self.url_blocks())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
            );
        (tab_bar, body, footer_left, footer_right)
    }
}

impl Render for ConnectionFormView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let delete_id = self.editing.as_ref().map(|e| e.original.id.clone());
        // An edit closing mid-save would be stored but never applied live.
        let edit_saving = self.saving && self.editing.is_some();
        let (size, policy, allow_esc) = modal_spec(ModalKind::ConnectionForm, edit_saving, false);
        let picking = self.step == Step::Picker;
        let save_label = if self.editing.is_some() {
            tr("Save changes")
        } else {
            tr("Save")
        };
        let title = match (&self.editing, self.step) {
            (Some(editing), _) => trf!("Edit \"{name}\"", name = editing.original.name),
            (None, Step::Picker) => tr("New connection").to_string(),
            (None, Step::Form) => trf!("New {engine} connection", engine = engine_label(self.model.engine)),
        };
        // Step 2's parts are only built when shown.
        let (tab_bar, body_inner, footer_left, footer_right) = if picking {
            (
                None,
                engine_picker::render_body(self, cx),
                None,
                engine_picker::render_footer(self, cx),
            )
        } else {
            let (tab_bar, body, footer_left, footer_right) =
                self.render_form_parts(delete_id, edit_saving, save_label, cx);
            (Some(tab_bar), body, Some(footer_left), footer_right)
        };
        let back = !picking && self.editing.is_none();

        let header_extra = div()
            .flex()
            .items_center()
            .gap_1p5()
            .when(picking, |d| {
                d.child(
                    Icon::new(IconName::PlugZap)
                        .size(px(14.))
                        .text_color(rgb(p.accent)),
                )
            })
            .when(!picking, |d| {
                d.child(engine_badge(self.model.engine, px(18.), cx))
            })
            .when(back, |d| {
                d.child(
                    icon_button("connection-back", IconName::ChevronLeft, tr("Back")).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.back_to_picker(window, cx)
                        }),
                    ),
                )
            })
            .into_any_element();

        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when_some(tab_bar, |d, tab_bar| {
                d.child(
                    div()
                        .flex_none()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .child(tab_bar),
                )
            })
            .child(
                div()
                    .id("connection-form")
                    .h(px(BODY_HEIGHT))
                    .flex_shrink_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .child(body_inner),
            );

        let weak = cx.entity().downgrade();
        modal_shell(
            "connection-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                if allow_esc {
                    weak.update(cx, |this, cx| this.cancel(cx)).ok();
                }
            },
            title,
            Some(header_extra),
            body,
            footer_left,
            footer_right,
            cx,
        )
        .when(picking, |d| {
            d.key_context(ENGINE_PICKER)
                .on_action(cx.listener(|this, _: &SelectPrev, _, cx| {
                    this.picker.step(-1);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                    this.picker.step(1);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SelectLeft, _, cx| {
                    this.picker.step(-1);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &SelectRight, _, cx| {
                    this.picker.step(1);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &ConfirmSelection, window, cx| {
                    this.go_to_form(window, cx)
                }))
        })
        .when(!picking, |d| {
            d.on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                let primary = ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform;
                if primary && ev.keystroke.key.eq_ignore_ascii_case("enter") {
                    this.save(cx);
                }
            }))
        })
        .track_focus(&self.focus)
        .focus_trap("connection-dialog-trap", &self.focus)
    }
}

struct SecretBoxProps<'a> {
    label: &'static str,
    clear_id: &'static str,
    input: &'a Entity<InputState>,
    clearable: bool,
    file_picker: bool,
    help: Option<&'static str>,
    error: Option<String>,
}

struct DeclarativeFieldMeta {
    id: &'static str,
    label: &'static str,
    placeholder: &'static str,
    help: Option<&'static str>,
    kind: CloudFieldKind,
    file_picker: bool,
}

impl From<&ExtraFieldSpec> for DeclarativeFieldMeta {
    fn from(spec: &ExtraFieldSpec) -> Self {
        Self {
            id: spec.id,
            label: tr(spec.label),
            placeholder: tr(spec.placeholder),
            help: spec.help.map(tr),
            kind: spec.kind,
            file_picker: false,
        }
    }
}

impl From<&CloudFieldSpec> for DeclarativeFieldMeta {
    fn from(spec: &CloudFieldSpec) -> Self {
        Self {
            id: spec.id,
            label: tr(spec.label),
            placeholder: tr(spec.placeholder),
            help: spec.help.map(tr),
            kind: spec.kind,
            file_picker: spec.file_picker,
        }
    }
}

fn url_placeholder_for(engine: EngineKind) -> String {
    let spec = engine.spec();
    let scheme = spec.url_schemes.first().copied().unwrap_or("db");
    match spec.form_kind {
        ConnectionFormKind::File => format!("{scheme}:///path/to/database.db"),
        ConnectionFormKind::Server => {
            let port_part = spec
                .default_port
                .map(|p| format!(":{p}"))
                .unwrap_or_default();
            let db_part = spec.implicit_default_database.unwrap_or("database");
            format!("{scheme}://user:password@host{port_part}/{db_part}")
        }
        ConnectionFormKind::Cloud(_) => String::new(),
    }
}
