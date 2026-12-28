//! Cloud Auth & Discovery modal:
//! - Tab 1: Discover AWS RDS / Aurora instances from an AWS CLI profile & region, with optional
//!   AWS IAM token auth enabled automatically.
//! - Tab 2: Quick setup for Google Cloud SQL Auth Proxy, Cloudflare Access (`cloudflared`), and
//!   SOCKS5 proxy connections.

use manta_app::i18n::{mark, tr};
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, checkbox_sized};
use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::manta_bundle::default_port_for_cloud_preset_engine;
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{engine_badge, ghost_button, pill, primary_button, section_label};
use manta_app::ui::theme_runtime::{mono_font, mono_font_size, palette, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{
    ConnectionConfig, EngineKind, EnvTag, ResolvedSecrets, Socks5ProxyConfig, TlsConfig,
};
use manta_drivers::cloud_auth::{
    DiscoveredRdsInstance, cloud_sql_proxy_tunnel, cloudflare_access_tunnel,
    discover_aws_rds_instances,
};
use manta_drivers::store::ConnectionStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudTab {
    AwsRds,
    CloudTunnels,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BusyAction {
    Discover,
    Import,
    Create,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TunnelPreset {
    CloudSql,
    CloudflareAccess,
    Socks5,
}

impl TunnelPreset {
    const ALL: [Self; 3] = [Self::CloudSql, Self::CloudflareAccess, Self::Socks5];

    fn label(self) -> &'static str {
        match self {
            Self::CloudSql => "Cloud SQL Auth Proxy",
            Self::CloudflareAccess => "Cloudflare Access",
            Self::Socks5 => mark("SOCKS5 Proxy"),
        }
    }

    fn target_label(self) -> &'static str {
        match self {
            Self::CloudSql => tr("Cloud SQL instance connection name"),
            Self::CloudflareAccess => tr("Cloudflare Access hostname"),
            Self::Socks5 => tr("SOCKS5 proxy host"),
        }
    }

    fn aux_port_label(self) -> &'static str {
        match self {
            Self::CloudSql | Self::CloudflareAccess => tr("Local port"),
            Self::Socks5 => tr("Proxy port"),
        }
    }
}

pub enum CloudDiscoveryEvent {
    ConnectionsChanged,
    Closed,
}

impl EventEmitter<CloudDiscoveryEvent> for CloudDiscoveryDialog {}

pub struct CloudDiscoveryDialog {
    tab: CloudTab,
    store: Arc<ConnectionStore>,
    aws_profile: Entity<InputState>,
    aws_region: Entity<InputState>,
    use_iam_auth: bool,
    discovered: Vec<(DiscoveredRdsInstance, bool)>,
    existing_endpoints: HashSet<(String, u16)>,
    preset: TunnelPreset,
    preset_engine: EngineKind,
    preset_env: EnvTag,
    port_edited: bool,
    suppress_port_edit: bool,
    conn_name: Entity<InputState>,
    target_input: Entity<InputState>,
    db_host_input: Entity<InputState>,
    db_port_input: Entity<InputState>,
    db_user_input: Entity<InputState>,
    db_name_input: Entity<InputState>,
    local_or_proxy_port: Entity<InputState>,
    busy_action: Option<BusyAction>,
    status: Option<(bool, String)>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

fn collect_existing_endpoints(store: &ConnectionStore) -> HashSet<(String, u16)> {
    store
        .list()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| {
            let host = c.host?.trim().to_ascii_lowercase();
            let port = c.port.unwrap_or_else(|| default_port_for_cloud_preset_engine(c.engine));
            (!host.is_empty()).then_some((host, port))
        })
        .collect()
}

fn format_aws_error(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("no such file or directory")
        || lower.contains("os error 2")
        || lower.contains("program not found")
        || lower.contains("not found")
    {
        tr("AWS CLI (`aws`) not found in PATH. Install AWS CLI v2 and configure credentials first.")
            .into()
    } else {
        err.to_string()
    }
}

fn field_label(text: &'static str, color: u32) -> impl IntoElement {
    div()
        .type_role(TypeRole::Body)
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(text)
}

impl CloudDiscoveryDialog {
    pub fn new(
        store: Arc<ConnectionStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let existing_endpoints = collect_existing_endpoints(&store);
        let aws_profile = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("AWS profile (blank = default)"))
        });
        let aws_region = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Region e.g. us-east-1 (optional)"))
        });
        let conn_name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Connection name (e.g. Prod Cloud SQL)"))
        });
        let target_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("project:region:instance (Cloud SQL)")
        });
        let db_host_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("DB host (for SOCKS5, e.g. 10.0.1.5)"))
        });
        let db_port_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("5432");
            s.set_value("5432", window, cx);
            s
        });
        let db_user_input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("DB username")));
        let db_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("Default database (optional)")));
        let local_or_proxy_port = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("15432");
            s.set_value("15432", window, cx);
            s
        });

        let port_sub = cx.subscribe(&db_port_input, |this: &mut Self, _, ev: &InputEvent, _| {
            if matches!(ev, InputEvent::Change) && !this.suppress_port_edit {
                this.port_edited = true;
            }
        });

        Self {
            tab: CloudTab::AwsRds,
            store,
            aws_profile,
            aws_region,
            use_iam_auth: true,
            discovered: Vec::new(),
            existing_endpoints,
            preset: TunnelPreset::CloudSql,
            preset_engine: EngineKind::Postgres,
            preset_env: EnvTag::Staging,
            port_edited: false,
            suppress_port_edit: false,
            conn_name,
            target_input,
            db_host_input,
            db_port_input,
            db_user_input,
            db_name_input,
            local_or_proxy_port,
            busy_action: None,
            status: None,
            focus: cx.focus_handle(),
            _subscriptions: vec![port_sub],
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.aws_profile.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub fn is_busy(&self) -> bool {
        self.busy_action.is_some()
    }

    fn is_existing_rds(&self, inst: &DiscoveredRdsInstance) -> bool {
        self.existing_endpoints
            .contains(&(inst.host.trim().to_ascii_lowercase(), inst.port))
    }

    fn discover_rds(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let profile = self.aws_profile.read(cx).value().trim().to_string();
        let region = self.aws_region.read(cx).value().trim().to_string();
        let store = self.store.clone();
        self.busy_action = Some(BusyAction::Discover);
        self.status = Some((false, tr("Querying AWS RDS…").into()));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let existing = collect_existing_endpoints(&store);
                    let p = (!profile.is_empty()).then_some(profile.as_str());
                    let r = (!region.is_empty()).then_some(region.as_str());
                    discover_aws_rds_instances(p, r).map(|list| (list, existing))
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy_action = None;
                match res {
                    Ok((list, existing)) => {
                        d.existing_endpoints = existing;
                        let count = list.len();
                        let mut existing_count = 0usize;
                        d.discovered = list
                            .into_iter()
                            .map(|i| {
                                let already = d.is_existing_rds(&i);
                                if already {
                                    existing_count += 1;
                                }
                                (i, !already)
                            })
                            .collect();
                        d.status = Some((
                            false,
                            if count == 0 {
                                tr("No supported RDS/Aurora instances found in this profile/region")
                                    .into()
                            } else if existing_count > 0 {
                                trf!("Discovered {count} RDS/Aurora instance(s) ({existing} already saved)", count = count, existing = existing_count)
                            } else {
                                trf!("Discovered {count} RDS/Aurora instance(s)", count = count)
                            },
                        ));
                    }
                    Err(err) => {
                        d.status = Some((true, format_aws_error(&err.to_string())));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_selected_rds(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let selected: Vec<DiscoveredRdsInstance> = self
            .discovered
            .iter()
            .filter(|(_, checked)| *checked)
            .map(|(inst, _)| inst.clone())
            .collect();
        if selected.is_empty() {
            return;
        }
        let profile = {
            let v = self.aws_profile.read(cx).value().trim().to_string();
            (!v.is_empty()).then_some(v)
        };
        let use_iam = self.use_iam_auth;
        let store = self.store.clone();
        self.busy_action = Some(BusyAction::Import);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut existing = collect_existing_endpoints(&store);
                    let mut imported = 0usize;
                    let mut skipped = 0usize;
                    for inst in selected {
                        let key = (inst.host.trim().to_ascii_lowercase(), inst.port);
                        if existing.contains(&key) {
                            skipped += 1;
                            continue;
                        }
                        let iam = use_iam && inst.iam_auth_enabled;
                        let cfg = inst.to_connection_config(iam, profile.clone());
                        store
                            .save(cfg, ResolvedSecrets::default())
                            .map_err(|e| e.to_string())?;
                        existing.insert(key);
                        imported += 1;
                    }
                    Ok::<(usize, usize, HashSet<(String, u16)>), String>((
                        imported, skipped, existing,
                    ))
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy_action = None;
                match res {
                    Ok((imported, skipped, existing)) => {
                        d.existing_endpoints = existing;
                        for (inst, checked) in &mut d.discovered {
                            if d.existing_endpoints
                                .contains(&(inst.host.trim().to_ascii_lowercase(), inst.port))
                            {
                                *checked = false;
                            }
                        }
                        let msg = if skipped > 0 {
                            trf!("Imported {count} AWS RDS connection(s) ({skipped} skipped — already exist)", count = imported, skipped = skipped)
                        } else {
                            trf!("Imported {count} AWS RDS connection(s)", count = imported)
                        };
                        d.status = Some((false, msg));
                        if imported > 0 {
                            cx.emit(CloudDiscoveryEvent::ConnectionsChanged);
                        }
                    }
                    Err(err) => {
                        d.status = Some((true, err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn create_tunnel_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let name = self.conn_name.read(cx).value().trim().to_string();
        let target = self.target_input.read(cx).value().trim().to_string();
        let db_host = self.db_host_input.read(cx).value().trim().to_string();
        let db_port: u16 = self
            .db_port_input
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or_else(|_| default_port_for_cloud_preset_engine(self.preset_engine));
        let db_user = self.db_user_input.read(cx).value().trim().to_string();
        let db_name = self.db_name_input.read(cx).value().trim().to_string();
        let aux_port: u16 = self
            .local_or_proxy_port
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(15432);

        if name.is_empty() || target.is_empty() {
            self.status = Some((
                true,
                tr("Enter a connection name and target/proxy address").into(),
            ));
            cx.notify();
            return;
        }

        let mut cfg = ConnectionConfig::new(name.clone(), self.preset_engine, self.preset_env);
        cfg.username = (!db_user.is_empty()).then_some(db_user);
        cfg.default_database = (!db_name.is_empty()).then_some(db_name);
        cfg.tls = TlsConfig {
            enabled: true,
            ..Default::default()
        };

        match self.preset {
            TunnelPreset::CloudSql => {
                let tunnel = match cloud_sql_proxy_tunnel(&target, aux_port, None) {
                    Ok(t) => t,
                    Err(e) => {
                        self.status = Some((true, e.to_string()));
                        cx.notify();
                        return;
                    }
                };
                cfg.host = Some("127.0.0.1".into());
                cfg.port = Some(aux_port);
                cfg.tunnel_command = Some(tunnel);
                cfg.group = Some("Cloud SQL".into());
            }
            TunnelPreset::CloudflareAccess => {
                let tunnel = match cloudflare_access_tunnel(&target, aux_port) {
                    Ok(t) => t,
                    Err(e) => {
                        self.status = Some((true, e.to_string()));
                        cx.notify();
                        return;
                    }
                };
                cfg.host = Some("127.0.0.1".into());
                cfg.port = Some(aux_port);
                cfg.tunnel_command = Some(tunnel);
                cfg.group = Some("Cloudflare Access".into());
            }
            TunnelPreset::Socks5 => {
                if db_host.is_empty() {
                    self.status = Some((true, tr("Enter the target database host for SOCKS5").into()));
                    cx.notify();
                    return;
                }
                cfg.host = Some(db_host);
                cfg.port = Some(db_port);
                cfg.socks5_proxy = Some(Socks5ProxyConfig {
                    host: target,
                    port: aux_port,
                    username: None,
                });
                cfg.group = Some("SOCKS5".into());
            }
        }

        let store = self.store.clone();
        self.busy_action = Some(BusyAction::Create);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    store
                        .save(cfg, ResolvedSecrets::default())
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update_in(cx, |d, window, cx| {
                d.busy_action = None;
                match res {
                    Ok(_) => {
                        d.conn_name.update(cx, |s, cx| s.set_value("", window, cx));
                        d.target_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        d.db_host_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        d.db_user_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        d.db_name_input
                            .update(cx, |s, cx| s.set_value("", window, cx));
                        d.status = Some((false, trf!("Created connection '{name}'", name = name)));
                        cx.emit(CloudDiscoveryEvent::ConnectionsChanged);
                    }
                    Err(err) => d.status = Some((true, err)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn tunnel_command_preview(&self, cx: &Context<Self>) -> Option<String> {
        let target = {
            let v = self.target_input.read(cx).value().trim().to_string();
            if v.is_empty() {
                match self.preset {
                    TunnelPreset::CloudSql => "<project:region:instance>".into(),
                    TunnelPreset::CloudflareAccess => "<db.internal.example.com>".into(),
                    TunnelPreset::Socks5 => return None,
                }
            } else {
                v
            }
        };
        let port = {
            let v = self.local_or_proxy_port.read(cx).value().trim().to_string();
            if v.is_empty() { "15432".into() } else { v }
        };
        match self.preset {
            TunnelPreset::CloudSql => Some(format!("cloud-sql-proxy {target} --port {port}")),
            TunnelPreset::CloudflareAccess => Some(format!(
                "cloudflared access tcp --hostname {target} --url 127.0.0.1:{port}"
            )),
            TunnelPreset::Socks5 => None,
        }
    }
}

impl Render for CloudDiscoveryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let busy = self.is_busy();
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, busy, false);
        let selected_idx = match self.tab {
            CloudTab::AwsRds => 0,
            CloudTab::CloudTunnels => 1,
        };

        let tabs = div()
            .px_4()
            .pt_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                TabBar::new("cloud-discovery-tabs")
                    .selected_index(selected_idx)
                    .on_click(cx.listener(|this, idx: &usize, window, cx| {
                        this.tab = if *idx == 0 {
                            CloudTab::AwsRds
                        } else {
                            CloudTab::CloudTunnels
                        };
                        this.status = None;
                        match this.tab {
                            CloudTab::AwsRds => {
                                this.aws_profile
                                    .read(cx)
                                    .focus_handle(cx)
                                    .focus(window, cx);
                            }
                            CloudTab::CloudTunnels => {
                                this.conn_name.read(cx).focus_handle(cx).focus(window, cx);
                            }
                        }
                        cx.notify();
                    }))
                    .child(Tab::new().label("AWS RDS & IAM"))
                    .child(Tab::new().label("Cloud SQL · Cloudflare · SOCKS5")),
            );

        let content = match self.tab {
            CloudTab::AwsRds => {
                let selected_count = self.discovered.iter().filter(|(_, c)| *c).count();
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .p_4()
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
                                    .child(field_label(tr("AWS CLI profile"), p.text))
                                    .child(
                                        Input::new(&self.aws_profile)
                                            .manta_input(InputSize::Regular),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(tr("AWS region"), p.text))
                                    .child(
                                        Input::new(&self.aws_region)
                                            .manta_input(InputSize::Regular),
                                    ),
                            ),
                    )
                    .child(
                        checkbox_sized(Checkbox::new("cloud-rds-iam"))
                            .label(tr("Enable AWS IAM SigV4 token auth for IAM-enabled instances"))
                            .checked(self.use_iam_auth)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.use_iam_auth = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                primary_button(
                                    "cloud-discover-rds",
                                    tr("Discover RDS / Aurora"),
                                    Some(IconName::Search),
                                )
                                .loading(self.busy_action == Some(BusyAction::Discover))
                                .disabled(busy)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.discover_rds(cx);
                                })),
                            )
                            .when(selected_count > 0, |d| {
                                d.child(
                                    ghost_button(
                                        "cloud-import-rds",
                                        trf!("Import Selected ({count})", count = selected_count),
                                        Some(IconName::Import),
                                    )
                                    .loading(self.busy_action == Some(BusyAction::Import))
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.import_selected_rds(cx);
                                    })),
                                )
                            }),
                    )
                    .when(self.discovered.is_empty(), |d| {
                        d.child(
                            div()
                                .p_3()
                                .corner_md()
                                .bg(rgb(p.panel))
                                .border_1()
                                .border_color(rgb(p.border))
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("Requires AWS CLI (`aws`) installed and authenticated. Click Discover RDS / Aurora to scan your account.")),
                        )
                    })
                    .when(!self.discovered.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(section_label(
                                    tr("Discovered instances"),
                                    Some(self.discovered.len()),
                                    cx,
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .child(
                                            ghost_button("rds-select-all", tr("Select All"), None)
                                                .disabled(busy)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        for (_, checked) in &mut this.discovered {
                                                            *checked = true;
                                                        }
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                        .child(
                                            ghost_button("rds-select-none", tr("None"), None)
                                                .disabled(busy)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        for (_, checked) in &mut this.discovered {
                                                            *checked = false;
                                                        }
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                ),
                        )
                        .children(self.discovered.iter().enumerate().map(|(idx, (inst, checked))| {
                            let exists = self.is_existing_rds(inst);
                            div()
                                .id(("rds-inst", idx))
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_1()
                                .corner_md()
                                .bg(rgb(p.panel))
                                .border_1()
                                .border_color(rgb(p.border))
                                .child(
                                    checkbox_sized(Checkbox::new(
                                        SharedString::from(format!("rds-chk-{idx}")),
                                    ))
                                        .checked(*checked)
                                        .on_click(cx.listener(move |this, val: &bool, _, cx| {
                                            if let Some(slot) = this.discovered.get_mut(idx) {
                                                slot.1 = *val;
                                                cx.notify();
                                            }
                                        })),
                                )
                                .child(engine_badge(inst.engine, px(18.), cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .type_role(TypeRole::Body)
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(p.text))
                                                .child(inst.identifier.clone()),
                                        )
                                        .child(
                                            div()
                                                .type_role(TypeRole::Secondary)
                                                .text_color(rgb(p.muted))
                                                .truncate()
                                                .child(format!(
                                                    "{}:{} · {}",
                                                    inst.host, inst.port, inst.region
                                                )),
                                        ),
                                )
                                .when(exists, |r| {
                                    r.child(pill(
                                        tr("Exists"),
                                        None,
                                        p.warning,
                                        with_alpha(p.warning, 0.14),
                                    ))
                                })
                                .when(inst.iam_auth_enabled, |r| {
                                    r.child(pill(
                                        "IAM",
                                        None,
                                        p.success,
                                        with_alpha(p.success, 0.14),
                                    ))
                                })
                        }))
                    })
                    .into_any_element()
            }
            CloudTab::CloudTunnels => {
                let preview = self.tunnel_command_preview(cx);
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_4()
                    .child(
                        div().flex().flex_wrap().gap_1p5().children(
                            TunnelPreset::ALL.into_iter().map(|preset| {
                                ghost_button(
                                    SharedString::from(format!("tunnel-preset-{}", preset.label())),
                                    tr(preset.label()),
                                    None,
                                )
                                .selected(self.preset == preset)
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.preset = preset;
                                    let (ph, default_port) = match preset {
                                        TunnelPreset::CloudSql => {
                                            ("project:region:instance (Cloud SQL)", "15432")
                                        }
                                        TunnelPreset::CloudflareAccess => {
                                            ("db.internal.example.com (Cloudflare Access)", "15433")
                                        }
                                        TunnelPreset::Socks5 => {
                                            (tr("127.0.0.1 (SOCKS5 proxy host)"), "1080")
                                        }
                                    };
                                    this.target_input
                                        .update(cx, |s, cx| s.set_placeholder(ph, window, cx));
                                    this.local_or_proxy_port
                                        .update(cx, |s, cx| s.set_value(default_port, window, cx));
                                    cx.notify();
                                }))
                            }),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div().flex().gap_1p5().children(
                                    [
                                        EngineKind::Postgres,
                                        EngineKind::MySql,
                                        EngineKind::MsSql,
                                        EngineKind::ClickHouse,
                                    ]
                                    .into_iter()
                                    .map(|eng| {
                                        ghost_button(
                                            SharedString::from(format!("cloud-eng-{eng:?}")),
                                            eng.short_badge(),
                                            None,
                                        )
                                        .selected(self.preset_engine == eng)
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, window, cx| {
                                                this.preset_engine = eng;
                                                if !this.port_edited {
                                                    let port_str =
                                                        default_port_for_cloud_preset_engine(eng)
                                                            .to_string();
                                                    this.suppress_port_edit = true;
                                                    this.db_port_input.update(cx, |s, cx| {
                                                        s.set_placeholder(
                                                            port_str.clone(),
                                                            window,
                                                            cx,
                                                        );
                                                        s.set_value(port_str, window, cx);
                                                    });
                                                    this.suppress_port_edit = false;
                                                }
                                                cx.notify();
                                            },
                                        ))
                                    }),
                                ),
                            )
                            .child(
                                div().flex().gap_1().children(
                                    [
                                        (EnvTag::Local, mark("Local")),
                                        (EnvTag::Staging, mark("Staging")),
                                        (EnvTag::Prod, mark("Prod")),
                                    ]
                                    .into_iter()
                                    .map(|(tag, label)| {
                                        ghost_button(
                                            SharedString::from(format!("cloud-env-{label}")),
                                            tr(label),
                                            None,
                                        )
                                        .selected(self.preset_env == tag)
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.preset_env = tag;
                                            cx.notify();
                                        }))
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field_label(tr("Connection name"), p.text))
                            .child(Input::new(&self.conn_name).manta_input(InputSize::Regular)),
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
                                    .child(field_label(self.preset.target_label(), p.text))
                                    .child(
                                        Input::new(&self.target_input)
                                            .manta_input(InputSize::Regular),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(90.))
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(self.preset.aux_port_label(), p.text))
                                    .child(
                                        Input::new(&self.local_or_proxy_port)
                                            .manta_input(InputSize::Regular),
                                    ),
                            ),
                    )
                    .when(self.preset == TunnelPreset::Socks5, |d| {
                        d.child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label(tr("Database host"), p.text))
                                        .child(
                                            Input::new(&self.db_host_input)
                                                .manta_input(InputSize::Regular),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(90.))
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(field_label(tr("DB port"), p.text))
                                        .child(
                                            Input::new(&self.db_port_input)
                                                .manta_input(InputSize::Regular),
                                        ),
                                ),
                        )
                    })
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
                                    .child(field_label(tr("Username"), p.text))
                                    .child(
                                        Input::new(&self.db_user_input)
                                            .manta_input(InputSize::Regular),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(field_label(tr("Default database (optional)"), p.text))
                                    .child(
                                        Input::new(&self.db_name_input)
                                            .manta_input(InputSize::Regular),
                                    ),
                            ),
                    )
                    .when_some(preview, |d, cmd| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(field_label(tr("Tunnel command preview"), p.muted))
                                .child(
                                    div()
                                        .px_2p5()
                                        .py_1p5()
                                        .corner_md()
                                        .bg(rgb(p.panel))
                                        .border_1()
                                        .border_color(rgb(p.border))
                                        .font_family(mono_font(cx))
                                        .text_size(px(mono_font_size(cx)))
                                        .text_color(rgb(p.muted))
                                        .overflow_hidden()
                                        .child(cmd),
                                ),
                        )
                    })
                    .child(
                        div().flex().child(
                            primary_button(
                                "cloud-create-tunnel-conn",
                                tr("Create Connection"),
                                Some(IconName::Plus),
                            )
                            .loading(self.busy_action == Some(BusyAction::Create))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.create_tunnel_connection(window, cx);
                            })),
                        ),
                    )
                    .into_any_element()
            }
        };

        let body = div()
            .flex()
            .flex_col()
            .child(tabs)
            .child(
                div()
                    .id("cloud-discovery-scroll")
                    .max_h(ui_rem(370.))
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

        let footer_right = ghost_button("cloud-discovery-close", tr("Close"), None)
            .size(ButtonSize::Dialog)
            .disabled(busy)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if !this.is_busy() {
                    cx.emit(CloudDiscoveryEvent::Closed);
                }
            }));

        let weak = cx.entity().downgrade();
        modal_shell(
            "cloud-discovery-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                let _ = weak.update(cx, |d, cx| {
                    if !d.is_busy() {
                        cx.emit(CloudDiscoveryEvent::Closed);
                    }
                });
            },
            tr("Cloud Auth & RDS Discovery"),
            None,
            body,
            None,
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("cloud-discovery-dialog", &self.focus)
    }
}
