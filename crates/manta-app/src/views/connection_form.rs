//! "New connection" form. Field values and validation live in the GPUI-free
//! [`ConnectionForm`]; this view owns the text inputs and saves through [`ConnectionStore`]
//! off the UI thread.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::form::{
    ConnectionForm, ENGINES, Field, FieldError, SshAuth, default_port, engine_label,
};
use manta_app::ui::chrome::env_label;
use manta_app::ui::components::{
    ACCESS_PILL_ALPHA, composite, ghost_button, primary_button, section_label,
};
use manta_app::ui::theme_runtime::palette;
use manta_app::ui::tokens::Palette;
use manta_core::connection::{AccessMode, EngineKind, EnvTag};
use manta_drivers::store::ConnectionStore;
use tokio::runtime::Handle;

/// Emitted to the shell when the form is done.
pub enum FormEvent {
    /// The connection was saved under this id.
    Saved(String),
    Cancelled,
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
    tls_ca_cert: Entity<InputState>,
    tls_client_cert: Entity<InputState>,
    tls_client_key: Entity<InputState>,
    /// Typed fallback for the repo picker (the GTK picker hides dot-directories).
    repo_path: Entity<InputState>,
}

enum SaveError {
    Invalid(Vec<FieldError>),
    Store(String),
}

pub struct ConnectionFormView {
    /// Source of truth for the non-text fields; text fields are read from `inputs` on save.
    model: ConnectionForm,
    inputs: Inputs,
    errors: Vec<FieldError>,
    /// Save or picker failure shown above the buttons.
    status: Option<String>,
    saving: bool,
    store: Arc<ConnectionStore>,
    runtime: Handle,
}

impl EventEmitter<FormEvent> for ConnectionFormView {}

fn text_input(
    window: &mut Window,
    cx: &mut App,
    placeholder: &'static str,
    masked: bool,
    value: &str,
) -> Entity<InputState> {
    let value = value.to_string();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .masked(masked)
            .default_value(value)
    })
}

impl ConnectionFormView {
    pub fn new(
        store: Arc<ConnectionStore>,
        runtime: Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = ConnectionForm::new(EngineKind::Sqlite);
        let inputs = Inputs {
            name: text_input(window, cx, "My database", false, ""),
            host: text_input(window, cx, "localhost", false, ""),
            port: text_input(window, cx, "Port", false, &model.port),
            username: text_input(window, cx, "Username", false, ""),
            password: text_input(window, cx, "Password", true, ""),
            database: text_input(window, cx, "Default database (optional)", false, ""),
            file_path: text_input(window, cx, "/path/to/database.db", false, ""),
            sqlcipher_key: text_input(window, cx, "SQLCipher key (optional)", true, ""),
            ssh_host: text_input(window, cx, "bastion.example.com", false, ""),
            ssh_port: text_input(window, cx, "22", false, &model.ssh_port),
            ssh_username: text_input(window, cx, "SSH username", false, ""),
            ssh_password: text_input(window, cx, "SSH password", true, ""),
            ssh_key_path: text_input(window, cx, "~/.ssh/id_ed25519", false, ""),
            ssh_passphrase: text_input(window, cx, "Key passphrase (optional)", true, ""),
            tls_ca_cert: text_input(window, cx, "CA certificate path (optional)", false, ""),
            tls_client_cert: text_input(window, cx, "Client certificate path (mTLS)", false, ""),
            tls_client_key: text_input(window, cx, "Client key path (mTLS)", false, ""),
            repo_path: text_input(window, cx, "/path/to/project (optional)", false, ""),
        };
        Self {
            model,
            inputs,
            errors: Vec::new(),
            status: None,
            saving: false,
            store,
            runtime,
        }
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
        form.tls_ca_cert_path = v(&i.tls_ca_cert);
        form.tls_client_cert_path = v(&i.tls_client_cert);
        form.tls_client_key_path = v(&i.tls_client_key);
        let repo = v(&i.repo_path);
        form.project_repo_path = (!repo.trim().is_empty()).then(|| PathBuf::from(repo.trim()));
        form
    }

    /// Switches engine; replaces the port when it is empty or still the old engine's default.
    fn set_engine(&mut self, engine: EngineKind, window: &mut Window, cx: &mut Context<Self>) {
        let old_default = default_port(self.model.engine).map(|p| p.to_string());
        let current = self.inputs.port.read(cx).value().to_string();
        if current.trim().is_empty() || Some(current.trim()) == old_default.as_deref() {
            let new = default_port(engine)
                .map(|p| p.to_string())
                .unwrap_or_default();
            self.inputs
                .port
                .update(cx, |state, cx| state.set_value(new, window, cx));
        }
        self.model.engine = engine;
        self.errors.clear();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let form = self.collect(cx);
        self.status = None;
        self.errors = form.validate();
        if !self.errors.is_empty() {
            cx.notify();
            return;
        }
        self.saving = true;
        cx.notify();
        let store = self.store.clone();
        // Reading the client key and writing the OS keyring both block.
        let job = self.runtime.spawn_blocking(move || {
            let (cfg, secrets) = form.to_config_and_secrets().map_err(SaveError::Invalid)?;
            store
                .save(cfg, secrets)
                .map_err(|e| SaveError::Store(e.to_string()))
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |view, cx| {
                view.saving = false;
                match result {
                    Ok(Ok(cfg)) => cx.emit(FormEvent::Saved(cfg.id)),
                    Ok(Err(SaveError::Invalid(errors))) => view.errors = errors,
                    Ok(Err(SaveError::Store(msg))) => {
                        view.status = Some(format!("Could not save: {msg}"))
                    }
                    Err(e) => view.status = Some(format!("Could not save: {e}")),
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
                        }
                    }
                    Ok(Err(e)) => view.status = Some(format!("File picker unavailable: {e}")),
                    // Cancelled.
                    Ok(Ok(None)) | Err(_) => {}
                }
                cx.notify();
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
        let error = field.and_then(|f| self.error(f));
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_xs().text_color(rgb(p.muted)).child(label))
            .child(Input::new(input).small())
            .when_some(error, |d, msg| {
                d.child(div().text_xs().text_color(rgb(p.danger)).child(msg))
            })
    }

    fn render_engine_picker(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(ENGINES.into_iter().map(|engine| {
                Button::new(SharedString::from(format!("engine-{engine:?}")))
                    .label(engine_label(engine))
                    .small()
                    .outline()
                    .selected(engine == self.model.engine)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set_engine(engine, window, cx)
                    }))
            }))
    }

    fn render_env_picker(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .gap_1()
            .children([EnvTag::Local, EnvTag::Staging, EnvTag::Prod].map(|tag| {
                let label = env_label(tag);
                Button::new(SharedString::from(format!("env-{label}")))
                    .label(label)
                    .small()
                    .outline()
                    .selected(tag == self.model.env_tag)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.model.env_tag = tag;
                        cx.notify();
                    }))
            }))
    }

    fn render_file_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        section("Database file", cx)
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(
                        self.field(
                            p,
                            "File path",
                            &self.inputs.file_path,
                            Some(Field::FilePath),
                        )
                        .flex_1(),
                    )
                    .child(
                        ghost_button("browse-file", "Browse…", Some(IconName::FolderOpen))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.pick_path(
                                    false,
                                    "Select database file",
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
                    ),
            )
            .child(self.field(p, "SQLCipher key", &self.inputs.sqlcipher_key, None))
    }

    fn render_server_section(&self, cx: &App) -> Div {
        let p = palette(cx);
        section("Server", cx)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        self.field(p, "Host", &self.inputs.host, Some(Field::Host))
                            .flex_1(),
                    )
                    .child(
                        self.field(p, "Port", &self.inputs.port, Some(Field::Port))
                            .w(px(96.)),
                    ),
            )
            .child(self.field(p, "Username", &self.inputs.username, None))
            .child(self.field(p, "Password", &self.inputs.password, None))
            .child(self.field(p, "Database", &self.inputs.database, None))
    }

    fn render_ssh_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let enabled = self.model.ssh_enabled;
        let key_auth = self.model.ssh_auth == SshAuth::PrivateKey;
        section("SSH tunnel", cx)
            .child(
                Switch::new("ssh-enabled")
                    .checked(enabled)
                    .label("Connect through an SSH tunnel")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.ssh_enabled = *checked;
                        cx.notify();
                    })),
            )
            .when(enabled, |d| {
                d.child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            self.field(p, "SSH host", &self.inputs.ssh_host, Some(Field::SshHost))
                                .flex_1(),
                        )
                        .child(
                            self.field(p, "Port", &self.inputs.ssh_port, Some(Field::SshPort))
                                .w(px(96.)),
                        ),
                )
                .child(self.field(
                    p,
                    "SSH username",
                    &self.inputs.ssh_username,
                    Some(Field::SshUsername),
                ))
                .child(
                    div().flex().gap_1().children(
                        [
                            ("Password", SshAuth::Password),
                            ("Private key", SshAuth::PrivateKey),
                        ]
                        .map(|(label, auth)| {
                            Button::new(SharedString::from(format!("ssh-auth-{label}")))
                                .label(label)
                                .small()
                                .outline()
                                .selected(self.model.ssh_auth == auth)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.model.ssh_auth = auth;
                                    cx.notify();
                                }))
                        }),
                    ),
                )
                .when(!key_auth, |d| {
                    d.child(self.field(p, "SSH password", &self.inputs.ssh_password, None))
                })
                .when(key_auth, |d| {
                    d.child(self.field(
                        p,
                        "Private key path",
                        &self.inputs.ssh_key_path,
                        Some(Field::SshKeyPath),
                    ))
                    .child(self.field(
                        p,
                        "Key passphrase",
                        &self.inputs.ssh_passphrase,
                        None,
                    ))
                })
            })
    }

    fn render_tls_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let enabled = self.model.tls_enabled;
        section("TLS", cx)
            .child(
                Switch::new("tls-enabled")
                    .checked(enabled)
                    .label("Encrypt with TLS")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.tls_enabled = *checked;
                        cx.notify();
                    })),
            )
            .when(enabled, |d| {
                d.child(self.field(p, "CA certificate", &self.inputs.tls_ca_cert, None))
                    .child(self.field(
                        p,
                        "Client certificate",
                        &self.inputs.tls_client_cert,
                        Some(Field::TlsClientCert),
                    ))
                    .child(self.field(
                        p,
                        "Client key",
                        &self.inputs.tls_client_key,
                        Some(Field::TlsClientKey),
                    ))
                    .child(
                        Switch::new("tls-accept-invalid")
                            .checked(self.model.tls_accept_invalid_certs)
                            .label("Accept invalid server certificates (insecure)")
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.model.tls_accept_invalid_certs = *checked;
                                cx.notify();
                            })),
                    )
            })
    }

    fn render_workspace_section(&self, cx: &mut Context<Self>) -> Div {
        let p = palette(cx);
        let has_repo = !self.inputs.repo_path.read(cx).value().trim().is_empty();
        let mode = self.model.access_mode;
        section("Workspace & safety", cx)
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("Project repo path"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.inputs.repo_path).small()),
                    )
                    .child(
                        ghost_button("pick-repo", "Choose…", Some(IconName::FolderOpen)).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.pick_path(
                                    true,
                                    "Select project repository",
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
                            ghost_button("clear-repo", "Clear", None).on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.inputs
                                        .repo_path
                                        .update(cx, |state, cx| state.set_value("", window, cx));
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
            .child(
                Switch::new("read-only")
                    .checked(mode == AccessMode::ReadOnly)
                    .label("Read-only")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.access_mode = if *checked {
                            AccessMode::ReadOnly
                        } else {
                            AccessMode::ApprovalRequired
                        };
                        cx.notify();
                    })),
            )
            .child(
                Switch::new("auto-approve")
                    .checked(mode == AccessMode::AutoApprove)
                    .label("Auto-approve AI writes")
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.model.access_mode = if *checked {
                            AccessMode::AutoApprove
                        } else {
                            AccessMode::ApprovalRequired
                        };
                        cx.notify();
                    })),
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
                        .rounded(px(7.))
                        .bg(rgb(composite(p.warning, ACCESS_PILL_ALPHA, p.panel)))
                        .text_color(rgb(p.warning))
                        .text_xs()
                        .child(Icon::new(IconName::TriangleAlert).size_3().mt(px(2.)))
                        .child(div().flex_1().min_w_0().child(
                            "Warning: this is a prod connection. AI agents will be able to \
                             write to it without asking for approval.",
                        )),
                )
            })
    }
}

/// A titled group of fields.
fn section(title: &'static str, cx: &App) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .pt_4()
        .child(section_label(title, None, cx))
}

impl Render for ConnectionFormView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let file_engine = self.model.is_file_engine();
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .max_w(px(560.))
            .child(self.field(p, "Name", &self.inputs.name, Some(Field::Name)))
            .child(div().text_xs().text_color(rgb(p.muted)).child("Engine"))
            .child(self.render_engine_picker(cx))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(p.muted))
                    .child("Environment"),
            )
            .child(self.render_env_picker(cx))
            .when(file_engine, |d| d.child(self.render_file_section(cx)))
            .when(!file_engine, |d| {
                d.child(self.render_server_section(cx))
                    .child(self.render_ssh_section(cx))
                    .child(self.render_tls_section(cx))
            })
            .child(self.render_workspace_section(cx));
        let footer =
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(rgb(p.border))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(rgb(p.danger))
                        .when_some(self.status.clone(), |d, s| d.child(s)),
                )
                .child(ghost_button("cancel-connection", "Cancel", None).on_click(
                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(FormEvent::Cancelled)),
                ))
                .child(
                    primary_button("save-connection", "Save", None)
                        .loading(self.saving)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
                );
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .h(px(34.))
                    .px_4()
                    .border_b_1()
                    .border_color(rgb(p.border))
                    .bg(rgb(p.tabbar))
                    .child(
                        Icon::new(IconName::PlugZap)
                            .size(px(14.))
                            .text_color(rgb(p.accent)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("New connection"),
                    ),
            )
            .child(
                div()
                    .id("connection-form")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .child(body),
            )
            .child(footer)
    }
}
