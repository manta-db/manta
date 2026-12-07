//! Modal dialog for reusable Credential Profiles (Env, File, Command, 1Password CLI `op`,
//! HashiCorp Vault) and reusable SSH Tunnel Profiles, plus `$ENV_VAR` reference.

use std::path::PathBuf;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Icon, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec};
use manta_app::ui::components::{ghost_button, icon_button, pill, primary_button, section_label};
use manta_app::ui::theme_runtime::{palette, with_alpha};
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
            Self::Env => "Env Var",
            Self::File => "File",
            Self::Command => "Command",
            Self::OnePassword => "1Password",
            Self::Vault => "Vault",
        }
    }

    fn arg_placeholder(self) -> &'static str {
        match self {
            Self::Env => "DB_PASSWORD",
            Self::File => "/run/secrets/db_password",
            Self::Command => "aws ssm get-parameter --name /prod/db --query Parameter.Value --output text",
            Self::OnePassword => "op://Engineering/Prod DB/password",
            Self::Vault => "secret/data/prod/db",
        }
    }
}

pub enum ProfilesDialogEvent {
    Closed,
}

impl EventEmitter<ProfilesDialogEvent> for ProfilesDialog {}

pub struct ProfilesDialog {
    tab: ProfilesTab,
    data: ProfilesData,
    path: Option<PathBuf>,
    cred_kind: CredKind,
    cred_name: Entity<InputState>,
    cred_arg: Entity<InputState>,
    cred_vault_field: Entity<InputState>,
    ssh_name: Entity<InputState>,
    ssh_host: Entity<InputState>,
    ssh_port: Entity<InputState>,
    ssh_user: Entity<InputState>,
    ssh_key_path: Entity<InputState>,
    ssh_use_agent: bool,
    status: Option<(bool, String)>,
    focus: FocusHandle,
}

impl ProfilesDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = default_profiles_path();
        let data = path.as_deref().map(ProfilesData::load).unwrap_or_default();
        let cred_name = cx.new(|cx| InputState::new(window, cx).placeholder("Profile name (e.g. Prod Vault)"));
        let cred_arg =
            cx.new(|cx| InputState::new(window, cx).placeholder(CredKind::Env.arg_placeholder()));
        let cred_vault_field =
            cx.new(|cx| InputState::new(window, cx).placeholder("Vault field (default: password)"));
        let ssh_name = cx.new(|cx| InputState::new(window, cx).placeholder("Profile name (e.g. Prod Bastion)"));
        let ssh_host = cx.new(|cx| InputState::new(window, cx).placeholder("bastion.example.com or $SSH_HOST"));
        let ssh_port = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("22");
            s.set_value("22", window, cx);
            s
        });
        let ssh_user = cx.new(|cx| InputState::new(window, cx).placeholder("ubuntu or $USER"));
        let ssh_key_path = cx.new(|cx| InputState::new(window, cx).placeholder("~/.ssh/id_ed25519 (optional)"));

        Self {
            tab: ProfilesTab::Credentials,
            data,
            path,
            cred_kind: CredKind::Env,
            cred_name,
            cred_arg,
            cred_vault_field,
            ssh_name,
            ssh_host,
            ssh_port,
            ssh_user,
            ssh_key_path,
            ssh_use_agent: true,
            status: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn persist(&mut self) {
        if let Some(ref p) = self.path
            && let Err(e) = self.data.save(p)
        {
            self.status = Some((true, format!("Failed to save profiles: {e}")));
        }
    }

    fn add_credential_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.cred_name.read(cx).value().trim().to_string();
        let arg = self.cred_arg.read(cx).value().trim().to_string();
        if name.is_empty() || arg.is_empty() {
            self.status = Some((true, "Enter both a profile name and secret source".into()));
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
        self.data.credential_profiles.push(CredentialProfile {
            id: Uuid::new_v4().to_string(),
            name: name.clone(),
            source,
        });
        self.persist();
        self.cred_name.update(cx, |s, cx| s.set_value("", window, cx));
        self.cred_arg.update(cx, |s, cx| s.set_value("", window, cx));
        self.status = Some((false, format!("Saved credential profile '{name}'")));
        cx.notify();
    }

    fn test_credential(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(prof) = self.data.credential_profiles.get(idx).cloned() else {
            return;
        };
        self.status = Some((false, format!("Testing '{}'…", prof.name)));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { resolve_credential_source(&prof.source) })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.status = match res {
                    Ok(val) => Some((
                        false,
                        format!("'{}' resolved ({} chars)", prof.name, val.len()),
                    )),
                    Err(err) => Some((true, format!("'{}' failed: {err}", prof.name))),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_credential(&mut self, id: &str, cx: &mut Context<Self>) {
        self.data.credential_profiles.retain(|p| p.id != id);
        self.persist();
        cx.notify();
    }

    fn add_ssh_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            self.status = Some((true, "Enter SSH profile name, host, and username".into()));
            cx.notify();
            return;
        }
        self.data.ssh_profiles.push(SshTunnelProfile {
            id: Uuid::new_v4().to_string(),
            name: name.clone(),
            ssh: SshConfig {
                host,
                port,
                username: user,
                private_key_path: (!key_raw.is_empty()).then(|| PathBuf::from(key_raw)),
                secret_ref: None,
                use_agent: self.ssh_use_agent,
                jump_host: None,
            },
        });
        self.persist();
        self.ssh_name.update(cx, |s, cx| s.set_value("", window, cx));
        self.ssh_host.update(cx, |s, cx| s.set_value("", window, cx));
        self.status = Some((false, format!("Saved SSH profile '{name}'")));
        cx.notify();
    }

    fn delete_ssh(&mut self, id: &str, cx: &mut Context<Self>) {
        self.data.ssh_profiles.retain(|p| p.id != id);
        self.persist();
        cx.notify();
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

impl Render for ProfilesDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, false, false);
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
                    .on_click(cx.listener(|this, idx: &usize, _, cx| {
                        this.tab = if *idx == 0 {
                            ProfilesTab::Credentials
                        } else {
                            ProfilesTab::SshTunnels
                        };
                        this.status = None;
                        cx.notify();
                    }))
                    .child(Tab::new().label("Credential Profiles"))
                    .child(Tab::new().label("SSH Tunnel Profiles")),
            );

        let content = match self.tab {
            ProfilesTab::Credentials => div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("Tip: Connection host, username, database, and SSH fields also expand $ENV_VAR and ${ENV_VAR:-fallback} automatically at connect time."),
                )
                .child(
                    div().flex().flex_wrap().gap_1p5().children(
                        CredKind::ALL.into_iter().map(|kind| {
                            let active = self.cred_kind == kind;
                            ghost_button(
                                SharedString::from(format!("cred-kind-{}", kind.label())),
                                kind.label(),
                                None,
                            )
                            .xsmall()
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
                .child(Input::new(&self.cred_name).small())
                .child(Input::new(&self.cred_arg).small())
                .when(self.cred_kind == CredKind::Vault, |d| {
                    d.child(Input::new(&self.cred_vault_field).small())
                })
                .child(
                    div().flex().child(
                        primary_button("add-cred-profile", "Add Credential Profile", Some(IconName::Plus))
                            .small()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.add_credential_profile(window, cx);
                            })),
                    ),
                )
                .child(section_label(
                    "Saved credential profiles",
                    Some(self.data.credential_profiles.len()),
                    cx,
                ))
                .children(self.data.credential_profiles.iter().enumerate().map(|(i, prof)| {
                    let del_id = prof.id.clone();
                    div()
                        .id(("cred-profile-row", i))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(p.text)).child(prof.name.clone()))
                                .child(div().text_size(px(11.)).text_color(rgb(p.muted)).truncate().child(describe_source(&prof.source))),
                        )
                        .child(
                            ghost_button(SharedString::from(format!("test-cred-{i}")), "Test", None)
                                .xsmall()
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.test_credential(i, cx);
                                })),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("del-cred-{i}")),
                                IconName::Trash,
                                "Delete profile",
                            )
                            .xsmall()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.delete_credential(&del_id, cx);
                            })),
                        )
                }))
                .into_any_element(),
            ProfilesTab::SshTunnels => div()
                .flex()
                .flex_col()
                .gap_2p5()
                .p_4()
                .child(Input::new(&self.ssh_name).small())
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.ssh_host).small()))
                        .child(div().w(px(76.)).child(Input::new(&self.ssh_port).small())),
                )
                .child(Input::new(&self.ssh_user).small())
                .child(Input::new(&self.ssh_key_path).small())
                .child(
                    Checkbox::new("ssh-prof-agent")
                        .label("Authenticate with SSH Agent")
                        .checked(self.ssh_use_agent)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.ssh_use_agent = *checked;
                            cx.notify();
                        })),
                )
                .child(
                    div().flex().child(
                        primary_button("add-ssh-profile", "Add SSH Profile", Some(IconName::Plus))
                            .small()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.add_ssh_profile(window, cx);
                            })),
                    ),
                )
                .child(section_label(
                    "Saved SSH tunnel profiles",
                    Some(self.data.ssh_profiles.len()),
                    cx,
                ))
                .children(self.data.ssh_profiles.iter().enumerate().map(|(i, prof)| {
                    let del_id = prof.id.clone();
                    div()
                        .id(("ssh-profile-row", i))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(Icon::new(IconName::Terminal).size(px(13.)).text_color(rgb(p.accent)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(p.text)).child(prof.name.clone()))
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(p.muted))
                                        .truncate()
                                        .child(format!("{}@{}:{}", prof.ssh.username, prof.ssh.host, prof.ssh.port)),
                                ),
                        )
                        .when(prof.ssh.use_agent, |d| {
                            d.child(pill("Agent", None, p.accent, with_alpha(p.accent, 0.14)))
                        })
                        .child(
                            icon_button(
                                SharedString::from(format!("del-ssh-{i}")),
                                IconName::Trash,
                                "Delete SSH profile",
                            )
                            .xsmall()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.delete_ssh(&del_id, cx);
                            })),
                        )
                }))
                .into_any_element(),
        };

        let body = div()
            .id("profiles-dialog-body")
            .max_h(px(440.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(tabs)
            .child(content)
            .when_some(self.status.clone(), |d, (is_err, msg)| {
                d.child(
                    div()
                        .px_4()
                        .pb_3()
                        .text_xs()
                        .text_color(rgb(if is_err { p.danger } else { p.success }))
                        .child(msg),
                )
            });

        let footer_right = ghost_button("profiles-close", "Close", None)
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
            "Credential & SSH Tunnel Profiles",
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
