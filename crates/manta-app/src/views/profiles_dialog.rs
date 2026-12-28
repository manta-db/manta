//! Modal dialog for reusable Credential Profiles (Env, File, Command, 1Password CLI `op`,
//! HashiCorp Vault) and reusable SSH Tunnel Profiles, plus `$ENV_VAR` reference.

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, checkbox_sized};
use std::collections::HashMap;
use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{
    danger_button, ghost_button, icon_button, pill, primary_button, section_label,
};
use manta_app::ui::theme_runtime::{palette, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{CredentialProfile, CredentialSource, SshConfig, SshTunnelProfile};
use manta_drivers::profiles::{ProfilesData, default_profiles_path, resolve_credential_source};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProfilesTab {
    Credentials,
    SshTunnels,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredKind {
    Env,
    File,
    Command,
    OnePassword,
    Vault,
}

impl CredKind {
    const ALL: [Self; 5] = [
        Self::Env,
        Self::File,
        Self::Command,
        Self::OnePassword,
        Self::Vault,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Env => mark("Env Var"),
            Self::File => mark("File"),
            Self::Command => mark("Command"),
            Self::OnePassword => "1Password",
            Self::Vault => mark("Vault"),
        }
    }

    fn arg_label(self) -> &'static str {
        match self {
            Self::Env => tr("Environment variable name"),
            Self::File => tr("Secret file path"),
            Self::Command => tr("Shell command"),
            Self::OnePassword => tr("1Password secret reference"),
            Self::Vault => tr("Vault secret path"),
        }
    }

    fn arg_placeholder(self) -> &'static str {
        match self {
            Self::Env => "DB_PASSWORD",
            Self::File => "/run/secrets/db_password",
            Self::Command => {
                "aws ssm get-parameter --name /prod/db --query Parameter.Value --output text"
            }
            Self::OnePassword => "op://Engineering/Prod DB/password",
            Self::Vault => "secret/data/prod/db",
        }
    }
}

pub enum ProfilesDialogEvent {
    ProfileUpdated(String),
    Closed,
}

impl EventEmitter<ProfilesDialogEvent> for ProfilesDialog {}

pub struct ProfilesDialog {
    tab: ProfilesTab,
    data: ProfilesData,
    path: Option<PathBuf>,
    ref_counts: HashMap<String, usize>,
    cred_kind: CredKind,
    cred_name: Entity<InputState>,
    cred_arg: Entity<InputState>,
    cred_vault_field: Entity<InputState>,
    editing_cred_id: Option<String>,
    testing_id: Option<String>,
    confirm_delete_cred: Option<String>,
    ssh_name: Entity<InputState>,
    ssh_host: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_user: Entity<InputState>,
    ssh_key_path: Entity<InputState>,
    ssh_use_agent: bool,
    editing_ssh_id: Option<String>,
    confirm_delete_ssh: Option<String>,
    status: Option<(bool, String)>,
    focus: FocusHandle,
}

impl ProfilesDialog {
    pub fn new(
        ref_counts: HashMap<String, usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = default_profiles_path();
        let data = path.as_deref().map(ProfilesData::load).unwrap_or_default();
        let cred_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Profile name (e.g. Prod Vault)"))
        });
        let cred_arg =
            cx.new(|cx| InputState::new(window, cx).placeholder(CredKind::Env.arg_placeholder()));
        let cred_vault_field = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Vault field (default: password)"))
        });
        let ssh_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Profile name (e.g. Prod Bastion)"))
        });
        let ssh_host = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("bastion.example.com or $SSH_HOST"))
        });
        let ssh_port = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("22");
            s.set_value("22", window, cx);
            s
        });
        let ssh_user = cx.new(|cx| InputState::new(window, cx).placeholder(tr("ubuntu or $USER")));
        let ssh_key_path =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("~/.ssh/id_ed25519 (optional)")));

        Self {
            tab: ProfilesTab::Credentials,
            data,
            path,
            ref_counts,
            cred_kind: CredKind::Env,
            cred_name,
            cred_arg,
            cred_vault_field,
            editing_cred_id: None,
            testing_id: None,
            confirm_delete_cred: None,
            ssh_name,
            ssh_host,
            ssh_port,
            ssh_user,
            ssh_key_path,
            ssh_use_agent: true,
            editing_ssh_id: None,
            confirm_delete_ssh: None,
            status: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.cred_name.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn has_dirty_form(&self, cx: &Context<Self>) -> bool {
        self.editing_cred_id.is_some()
            || self.editing_ssh_id.is_some()
            || !self.cred_name.read(cx).value().trim().is_empty()
            || !self.cred_arg.read(cx).value().trim().is_empty()
            || !self.cred_vault_field.read(cx).value().trim().is_empty()
            || !self.ssh_name.read(cx).value().trim().is_empty()
            || !self.ssh_host.read(cx).value().trim().is_empty()
            || !self.ssh_user.read(cx).value().trim().is_empty()
            || !self.ssh_key_path.read(cx).value().trim().is_empty()
    }

    fn persist(&mut self) -> bool {
        let Some(ref p) = self.path else {
            self.status = Some((true, tr("Unable to determine profiles storage path").into()));
            return false;
        };
        if let Err(e) = self.data.save(p) {
            self.status = Some((true, trf!("Failed to save profiles: {err}", err = e)));
            return false;
        }
        true
    }

    fn clear_cred_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_cred_id = None;
        self.cred_name.update(cx, |s, cx| s.set_value("", window, cx));
        self.cred_arg.update(cx, |s, cx| s.set_value("", window, cx));
        self.cred_vault_field
            .update(cx, |s, cx| s.set_value("", window, cx));
    }

    fn clear_ssh_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_ssh_id = None;
        self.ssh_name.update(cx, |s, cx| s.set_value("", window, cx));
        self.ssh_host.update(cx, |s, cx| s.set_value("", window, cx));
        self.ssh_port.update(cx, |s, cx| s.set_value("22", window, cx));
        self.ssh_user.update(cx, |s, cx| s.set_value("", window, cx));
        self.ssh_key_path
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.ssh_use_agent = true;
    }

    fn start_edit_credential(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prof) = self.data.credential_profiles.get(idx).cloned() else {
            return;
        };
        self.editing_cred_id = Some(prof.id);
        self.confirm_delete_cred = None;
        self.cred_name
            .update(cx, |s, cx| s.set_value(prof.name, window, cx));
        let (kind, arg, vault_field) = match prof.source {
            CredentialSource::Env { var } => (CredKind::Env, var, String::new()),
            CredentialSource::File { path } => {
                (CredKind::File, path.display().to_string(), String::new())
            }
            CredentialSource::Command { command } => (CredKind::Command, command, String::new()),
            CredentialSource::OnePassword { reference } => {
                (CredKind::OnePassword, reference, String::new())
            }
            CredentialSource::Vault { path, field } => (CredKind::Vault, path, field),
        };
        self.cred_kind = kind;
        self.cred_arg.update(cx, |s, cx| {
            s.set_placeholder(kind.arg_placeholder(), window, cx);
            s.set_value(arg, window, cx);
        });
        self.cred_vault_field
            .update(cx, |s, cx| s.set_value(vault_field, window, cx));
        self.cred_name.read(cx).focus_handle(cx).focus(window, cx);
        self.status = None;
        cx.notify();
    }

    fn save_credential_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.cred_name.read(cx).value().trim().to_string();
        let arg = self.cred_arg.read(cx).value().trim().to_string();
        if name.is_empty() || arg.is_empty() {
            self.status = Some((true, tr("Enter both a profile name and secret source").into()));
            cx.notify();
            return;
        }
        let source = match self.cred_kind {
            CredKind::Env => CredentialSource::Env { var: arg },
            CredKind::File => CredentialSource::File {
                path: PathBuf::from(arg),
            },
            CredKind::Command => CredentialSource::Command { command: arg },
            CredKind::OnePassword => CredentialSource::OnePassword { reference: arg },
            CredKind::Vault => {
                let field = self.cred_vault_field.read(cx).value().trim().to_string();
                CredentialSource::Vault {
                    path: arg,
                    field: if field.is_empty() {
                        "password".into()
                    } else {
                        field
                    },
                }
            }
        };

        let updated_id = if let Some(edit_id) = self.editing_cred_id.clone() {
            if let Some(existing) = self
                .data
                .credential_profiles
                .iter_mut()
                .find(|p| p.id == edit_id)
            {
                existing.name = name.clone();
                existing.source = source;
                Some(edit_id)
            } else {
                self.data.credential_profiles.push(CredentialProfile {
                    id: edit_id.clone(),
                    name: name.clone(),
                    source,
                });
                Some(edit_id)
            }
        } else {
            self.data.credential_profiles.push(CredentialProfile {
                id: Uuid::new_v4().to_string(),
                name: name.clone(),
                source,
            });
            None
        };

        if self.persist() {
            let status = if updated_id.is_some() {
                trf!("Updated credential profile '{name}'", name = name)
            } else {
                trf!("Saved credential profile '{name}'", name = name)
            };
            self.clear_cred_form(window, cx);
            self.status = Some((false, status));
            if let Some(id) = updated_id {
                cx.emit(ProfilesDialogEvent::ProfileUpdated(id));
            }
        }
        cx.notify();
    }

    fn test_credential(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.testing_id.is_some() {
            return;
        }
        let Some(prof) = self.data.credential_profiles.get(idx).cloned() else {
            return;
        };
        let prof_id = prof.id.clone();
        self.testing_id = Some(prof_id.clone());
        self.status = Some((false, trf!("Testing '{name}'…", name = prof.name)));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { resolve_credential_source(&prof.source) })
                .await;
            let _ = this.update(cx, |d, cx| {
                if d.testing_id.as_deref() == Some(prof_id.as_str()) {
                    d.testing_id = None;
                }
                d.status = match res {
                    Ok(val) => Some((
                        false,
                        trf!("'{name}' resolved ({count} chars)", name = prof.name, count = val.len()),
                    )),
                    Err(err) => Some((true, trf!("'{name}' failed: {err}", name = prof.name, err = err))),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn request_delete_credential(&mut self, id: String, cx: &mut Context<Self>) {
        if self.ref_counts.get(&id).copied().unwrap_or(0) > 0 {
            self.confirm_delete_cred = Some(id);
            cx.notify();
        } else {
            self.delete_credential(&id, cx);
        }
    }

    fn delete_credential(&mut self, id: &str, cx: &mut Context<Self>) {
        self.data.credential_profiles.retain(|p| p.id != id);
        if self.editing_cred_id.as_deref() == Some(id) {
            self.editing_cred_id = None;
        }
        self.confirm_delete_cred = None;
        if self.persist() {
            self.status = Some((false, tr("Deleted credential profile").into()));
            cx.emit(ProfilesDialogEvent::ProfileUpdated(id.to_string()));
        }
        cx.notify();
    }

    fn start_edit_ssh(&mut self, idx: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prof) = self.data.ssh_profiles.get(idx).cloned() else {
            return;
        };
        self.editing_ssh_id = Some(prof.id);
        self.confirm_delete_ssh = None;
        self.ssh_name
            .update(cx, |s, cx| s.set_value(prof.name, window, cx));
        self.ssh_host
            .update(cx, |s, cx| s.set_value(prof.ssh.host, window, cx));
        self.ssh_port
            .update(cx, |s, cx| s.set_value(prof.ssh.port.to_string(), window, cx));
        self.ssh_user
            .update(cx, |s, cx| s.set_value(prof.ssh.username, window, cx));
        self.ssh_key_path.update(cx, |s, cx| {
            s.set_value(
                prof.ssh
                    .private_key_path
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
                window,
                cx,
            );
        });
        self.ssh_use_agent = prof.ssh.use_agent;
        self.ssh_name.read(cx).focus_handle(cx).focus(window, cx);
        self.status = None;
        cx.notify();
    }

    fn save_ssh_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.ssh_name.read(cx).value().trim().to_string();
        let host = self.ssh_host.read(cx).value().trim().to_string();
        let user = self.ssh_user.read(cx).value().trim().to_string();
        let port: u16 = self
            .ssh_port
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(22);
        let key_raw = self.ssh_key_path.read(cx).value().trim().to_string();
        if name.is_empty() || host.is_empty() || user.is_empty() {
            self.status = Some((true, tr("Enter SSH profile name, host, and username").into()));
            cx.notify();
            return;
        }
        let ssh = SshConfig {
            host,
            port,
            username: user,
            private_key_path: (!key_raw.is_empty()).then(|| PathBuf::from(key_raw)),
            secret_ref: None,
            use_agent: self.ssh_use_agent,
            jump_host: None,
        };

        let updated_id = if let Some(edit_id) = self.editing_ssh_id.clone() {
            if let Some(existing) = self.data.ssh_profiles.iter_mut().find(|p| p.id == edit_id) {
                existing.name = name.clone();
                existing.ssh = ssh;
                Some(edit_id)
            } else {
                self.data.ssh_profiles.push(SshTunnelProfile {
                    id: edit_id.clone(),
                    name: name.clone(),
                    ssh,
                });
                Some(edit_id)
            }
        } else {
            self.data.ssh_profiles.push(SshTunnelProfile {
                id: Uuid::new_v4().to_string(),
                name: name.clone(),
                ssh,
            });
            None
        };

        if self.persist() {
            let status = if updated_id.is_some() {
                trf!("Updated SSH profile '{name}'", name = name)
            } else {
                trf!("Saved SSH profile '{name}'", name = name)
            };
            self.clear_ssh_form(window, cx);
            self.status = Some((false, status));
            if let Some(id) = updated_id {
                cx.emit(ProfilesDialogEvent::ProfileUpdated(id));
            }
        }
        cx.notify();
    }

    fn request_delete_ssh(&mut self, id: String, cx: &mut Context<Self>) {
        if self.ref_counts.get(&id).copied().unwrap_or(0) > 0 {
            self.confirm_delete_ssh = Some(id);
            cx.notify();
        } else {
            self.delete_ssh(&id, cx);
        }
    }

    fn delete_ssh(&mut self, id: &str, cx: &mut Context<Self>) {
        self.data.ssh_profiles.retain(|p| p.id != id);
        if self.editing_ssh_id.as_deref() == Some(id) {
            self.editing_ssh_id = None;
        }
        self.confirm_delete_ssh = None;
        if self.persist() {
            self.status = Some((false, tr("Deleted SSH profile").into()));
            cx.emit(ProfilesDialogEvent::ProfileUpdated(id.to_string()));
        }
        cx.notify();
    }

    fn browse_path(
        &mut self,
        prompt: &'static str,
        target: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = target.update_in(cx, |s, window, cx| {
                s.set_value(path.display().to_string(), window, cx);
            });
        })
        .detach();
    }
}

fn describe_source(src: &CredentialSource) -> String {
    match src {
        CredentialSource::Env { var } => format!("env: ${var}"),
        CredentialSource::File { path } => format!("file: {}", path.display()),
        CredentialSource::Command { command } => format!("cmd: {command}"),
        CredentialSource::OnePassword { reference } => format!("1Password: {reference}"),
        CredentialSource::Vault { path, field } => format!("Vault: {path} ({field})"),
    }
}

fn field_label(text: &'static str, color: u32) -> impl IntoElement {
    div()
        .type_role(TypeRole::Body)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(text)
}

impl Render for ProfilesDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let dirty = self.has_dirty_form(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, false, dirty);
        let selected_idx = match self.tab {
            ProfilesTab::Credentials => 0,
            ProfilesTab::SshTunnels => 1,
        };

        let tabs = div()
            .px_4()
            .pt_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                TabBar::new("profiles-tabs")
                    .selected_index(selected_idx)
                    .on_click(cx.listener(|this, idx: &usize, window, cx| {
                        this.tab = if *idx == 0 {
                            ProfilesTab::Credentials
                        } else {
                            ProfilesTab::SshTunnels
                        };
                        this.status = None;
                        this.confirm_delete_cred = None;
                        this.confirm_delete_ssh = None;
                        match this.tab {
                            ProfilesTab::Credentials => {
                                this.cred_name.read(cx).focus_handle(cx).focus(window, cx);
                            }
                            ProfilesTab::SshTunnels => {
                                this.ssh_name.read(cx).focus_handle(cx).focus(window, cx);
                            }
                        }
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr("Credential Profiles")))
                    .child(Tab::new().label(tr("SSH Tunnel Profiles"))),
            );

        let content = match self.tab {
            ProfilesTab::Credentials => {
                let editing = self.editing_cred_id.is_some();
                let cred_arg_entity = self.cred_arg.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .p_4()
                    .child(
                        div()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("Tip: Connection host, username, database, and SSH fields also expand $ENV_VAR and ${ENV_VAR:-fallback} automatically at connect time.")),
                    )
                    .child(
                        div().flex().flex_wrap().gap_1p5().children(
                            CredKind::ALL.into_iter().map(|kind| {
                                let active = self.cred_kind == kind;
                                ghost_button(
                                    SharedString::from(format!("cred-kind-{}", kind.label())),
                                    tr(kind.label()),
                                    None,
                                )
                                .selected(active)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.cred_kind = kind;
                                    this.cred_arg.update(cx, |s, cx| {
                                        s.set_placeholder(kind.arg_placeholder(), window, cx);
                                    });
                                    cx.notify();
                                }))
                            }),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label(tr("Profile name"), p.text))
                            .child(Input::new(&self.cred_name).manta_input(InputSize::Regular)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label(self.cred_kind.arg_label(), p.text))
                            .child(
                                div()
                                    .flex()
                                    .gap_1p5()
                                    .child(
                                        div().flex_1().child(
                                            Input::new(&self.cred_arg)
                                                .manta_input(InputSize::Regular),
                                        ),
                                    )
                                    .when(self.cred_kind == CredKind::File, |d| {
                                        d.child(
                                            ghost_button(
                                                "cred-file-browse",
                                                tr("Browse…"),
                                                Some(IconName::FolderOpen),
                                            )
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, window, cx| {
                                                    this.browse_path(
                                                        tr("Select secret file"),
                                                        cred_arg_entity.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                },
                                            )),
                                        )
                                    }),
                            ),
                    )
                    .when(self.cred_kind == CredKind::Vault, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label(tr("Vault field"), p.text))
                                .child(
                                    Input::new(&self.cred_vault_field)
                                        .manta_input(InputSize::Regular),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                primary_button(
                                    "add-cred-profile",
                                    if editing {
                                        tr("Update Credential Profile")
                                    } else {
                                        tr("Add Credential Profile")
                                    },
                                    Some(if editing { IconName::Check } else { IconName::Plus }),
                                )
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.save_credential_profile(window, cx);
                                })),
                            )
                            .when(editing, |d| {
                                d.child(
                                    ghost_button("cancel-edit-cred", tr("Cancel Edit"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.clear_cred_form(window, cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(section_label(
                        tr("Saved credential profiles"),
                        Some(self.data.credential_profiles.len()),
                        cx,
                    ))
                    .when(self.data.credential_profiles.is_empty(), |d| {
                        d.child(
                            div()
                                .py_3()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("No saved credential profiles yet. Add one above to reuse across connections.")),
                        )
                    })
                    .children(self.data.credential_profiles.iter().enumerate().map(|(i, prof)| {
                        let del_id = prof.id.clone();
                        let confirm_id = prof.id.clone();
                        let is_testing = self.testing_id.as_deref() == Some(prof.id.as_str());
                        let is_confirming =
                            self.confirm_delete_cred.as_deref() == Some(prof.id.as_str());
                        let ref_count = self.ref_counts.get(&prof.id).copied().unwrap_or(0);
                        let is_editing = self.editing_cred_id.as_deref() == Some(prof.id.as_str());

                        div()
                            .id(("cred-profile-row", i))
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .px_2()
                            .py_1p5()
                            .corner_md()
                            .bg(rgb(p.panel))
                            .border_1()
                            .border_color(rgb(if is_editing { p.accent } else { p.border }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .type_role(TypeRole::Body)
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(p.text))
                                                            .child(prof.name.clone()),
                                                    )
                                                    .when(ref_count > 0, |d| {
                                                        d.child(pill(
                                                            trf!("{count} conn", count = ref_count),
                                                            None,
                                                            p.muted,
                                                            with_alpha(p.muted, 0.14),
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .type_role(TypeRole::Secondary)
                                                    .text_color(rgb(p.muted))
                                                    .truncate()
                                                    .child(describe_source(&prof.source)),
                                            ),
                                    )
                                    .child(
                                        ghost_button(
                                            SharedString::from(format!("test-cred-{i}")),
                                            tr("Test"),
                                            None,
                                        )
                                        .loading(is_testing)
                                        .disabled(self.testing_id.is_some())
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.test_credential(i, cx);
                                        })),
                                    )
                                    .child(
                                        ghost_button(
                                            SharedString::from(format!("edit-cred-{i}")),
                                            tr("Edit"),
                                            None,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.start_edit_credential(i, window, cx);
                                            },
                                        )),
                                    )
                                    .child(
                                        icon_button(
                                            SharedString::from(format!("del-cred-{i}")),
                                            IconName::Trash,
                                            tr("Delete profile"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.request_delete_credential(del_id.clone(), cx);
                                        })),
                                    ),
                            )
                            .when(is_confirming, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(rgb(p.border))
                                        .child(
                                            div()
                                                .flex_1()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.warning))
                                                .child(trf!("Used by {count} connection(s). Delete anyway?", count = ref_count)),
                                        )
                                        .child(
                                            ghost_button(
                                                SharedString::from(format!("cancel-del-cred-{i}")),
                                                tr("Cancel"),
                                                None,
                                            )
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.confirm_delete_cred = None;
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            danger_button(
                                                SharedString::from(format!("confirm-del-cred-{i}")),
                                                tr("Delete"),
                                                None,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    this.delete_credential(&confirm_id, cx);
                                                },
                                            )),
                                        ),
                                )
                            })
                    }))
                    .into_any_element()
            }
            ProfilesTab::SshTunnels => {
                let editing = self.editing_ssh_id.is_some();
                let ssh_key_entity = self.ssh_key_path.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label(tr("Profile name"), p.text))
                            .child(Input::new(&self.ssh_name).manta_input(InputSize::Regular)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(tr("SSH host"), p.text))
                                    .child(
                                        Input::new(&self.ssh_host).manta_input(InputSize::Regular),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(76.))
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(tr("Port"), p.text))
                                    .child(
                                        Input::new(&self.ssh_port).manta_input(InputSize::Regular),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label(tr("SSH username"), p.text))
                            .child(Input::new(&self.ssh_user).manta_input(InputSize::Regular)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label(tr("Private key path (optional)"), p.text))
                            .child(
                                div()
                                    .flex()
                                    .gap_1p5()
                                    .child(
                                        div().flex_1().child(
                                            Input::new(&self.ssh_key_path)
                                                .manta_input(InputSize::Regular),
                                        ),
                                    )
                                    .child(
                                        ghost_button(
                                            "ssh-key-browse",
                                            tr("Browse…"),
                                            Some(IconName::FolderOpen),
                                        )
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.browse_path(
                                                    tr("Select SSH private key"),
                                                    ssh_key_entity.clone(),
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )),
                                    ),
                            ),
                    )
                    .child(
                        checkbox_sized(Checkbox::new("ssh-prof-agent"))
                            .label(tr("Authenticate with SSH Agent"))
                            .checked(self.ssh_use_agent)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.ssh_use_agent = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                primary_button(
                                    "add-ssh-profile",
                                    if editing {
                                        tr("Update SSH Profile")
                                    } else {
                                        tr("Add SSH Profile")
                                    },
                                    Some(if editing { IconName::Check } else { IconName::Plus }),
                                )
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.save_ssh_profile(window, cx);
                                })),
                            )
                            .when(editing, |d| {
                                d.child(
                                    ghost_button("cancel-edit-ssh", tr("Cancel Edit"), None)
                                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                            this.clear_ssh_form(window, cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(section_label(
                        tr("Saved SSH tunnel profiles"),
                        Some(self.data.ssh_profiles.len()),
                        cx,
                    ))
                    .when(self.data.ssh_profiles.is_empty(), |d| {
                        d.child(
                            div()
                                .py_3()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("No saved SSH tunnel profiles yet. Add a bastion above to share across connections.")),
                        )
                    })
                    .children(self.data.ssh_profiles.iter().enumerate().map(|(i, prof)| {
                        let del_id = prof.id.clone();
                        let confirm_id = prof.id.clone();
                        let is_confirming =
                            self.confirm_delete_ssh.as_deref() == Some(prof.id.as_str());
                        let ref_count = self.ref_counts.get(&prof.id).copied().unwrap_or(0);
                        let is_editing = self.editing_ssh_id.as_deref() == Some(prof.id.as_str());

                        div()
                            .id(("ssh-profile-row", i))
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .px_2()
                            .py_1p5()
                            .corner_md()
                            .bg(rgb(p.panel))
                            .border_1()
                            .border_color(rgb(if is_editing { p.accent } else { p.border }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Icon::new(IconName::Terminal)
                                            .size(px(13.))
                                            .text_color(rgb(p.accent)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .child(
                                                        div()
                                                            .type_role(TypeRole::Body)
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(p.text))
                                                            .child(prof.name.clone()),
                                                    )
                                                    .when(ref_count > 0, |d| {
                                                        d.child(pill(
                                                            trf!("{count} conn", count = ref_count),
                                                            None,
                                                            p.muted,
                                                            with_alpha(p.muted, 0.14),
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .type_role(TypeRole::Secondary)
                                                    .text_color(rgb(p.muted))
                                                    .truncate()
                                                    .child(format!(
                                                        "{}@{}:{}",
                                                        prof.ssh.username,
                                                        prof.ssh.host,
                                                        prof.ssh.port
                                                    )),
                                            ),
                                    )
                                    .when(prof.ssh.use_agent, |d| {
                                        d.child(pill(
                                            "Agent",
                                            None,
                                            p.accent,
                                            with_alpha(p.accent, 0.14),
                                        ))
                                    })
                                    .child(
                                        ghost_button(
                                            SharedString::from(format!("edit-ssh-{i}")),
                                            tr("Edit"),
                                            None,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.start_edit_ssh(i, window, cx);
                                            },
                                        )),
                                    )
                                    .child(
                                        icon_button(
                                            SharedString::from(format!("del-ssh-{i}")),
                                            IconName::Trash,
                                            tr("Delete SSH profile"),
                                        )
                                        .size(ButtonSize::IconSm)
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.request_delete_ssh(del_id.clone(), cx);
                                        })),
                                    ),
                            )
                            .when(is_confirming, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .pt_1()
                                        .border_t_1()
                                        .border_color(rgb(p.border))
                                        .child(
                                            div()
                                                .flex_1()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.warning))
                                                .child(trf!("Used by {count} connection(s). Delete anyway?", count = ref_count)),
                                        )
                                        .child(
                                            ghost_button(
                                                SharedString::from(format!("cancel-del-ssh-{i}")),
                                                tr("Cancel"),
                                                None,
                                            )
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.confirm_delete_ssh = None;
                                                cx.notify();
                                            })),
                                        )
                                        .child(
                                            danger_button(
                                                SharedString::from(format!("confirm-del-ssh-{i}")),
                                                tr("Delete"),
                                                None,
                                            )
                                            .on_click(cx.listener(
                                                move |this, _: &ClickEvent, _, cx| {
                                                    this.delete_ssh(&confirm_id, cx);
                                                },
                                            )),
                                        ),
                                )
                            })
                    }))
                    .into_any_element()
            }
        };

        let body = div()
            .flex()
            .flex_col()
            .child(tabs)
            .child(
                div()
                    .id("profiles-dialog-scroll")
                    .max_h(ui_rem(360.))
                    .overflow_y_scroll()
                    .min_h_0()
                    .child(content),
            )
            .when_some(self.status.clone(), |d, (is_err, msg)| {
                d.child(
                    div()
                        .px_4()
                        .py_2()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(if is_err { p.danger } else { p.success }))
                        .child(msg),
                )
            });

        let footer_right = ghost_button("profiles-close", tr("Close"), None)
            .size(ButtonSize::Dialog)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ProfilesDialogEvent::Closed)));

        let weak = cx.entity().downgrade();
        modal_shell(
            "profiles-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                let _ = weak.update(cx, |_, cx| cx.emit(ProfilesDialogEvent::Closed));
            },
            tr("Credential & SSH Tunnel Profiles"),
            None,
            body,
            None,
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("profiles-dialog", &self.focus)
    }
}
