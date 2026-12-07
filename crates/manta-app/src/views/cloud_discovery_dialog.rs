//! Cloud Auth & Discovery modal:
//! - Tab 1: Discover AWS RDS / Aurora instances from an AWS CLI profile & region, with optional
//!   AWS IAM token auth enabled automatically.
//! - Tab 2: Quick setup for Google Cloud SQL Auth Proxy, Cloudflare Access (`cloudflared`), and
//!   SOCKS5 proxy connections.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec};
use manta_app::ui::components::{engine_badge, ghost_button, pill, primary_button, section_label};
use manta_app::ui::theme_runtime::{palette, with_alpha};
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
            Self::Socks5 => "SOCKS5 Proxy",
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
    preset: TunnelPreset,
    preset_engine: EngineKind,
    conn_name: Entity<InputState>,
    target_input: Entity<InputState>,
    db_host_input: Entity<InputState>,
    db_port_input: Entity<InputState>,
    db_user_input: Entity<InputState>,
    db_name_input: Entity<InputState>,
    local_or_proxy_port: Entity<InputState>,
    busy: bool,
    status: Option<(bool, String)>,
    focus: FocusHandle,
}

impl CloudDiscoveryDialog {
    pub fn new(
        store: Arc<ConnectionStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let aws_profile = cx.new(|cx| InputState::new(window, cx).placeholder("AWS profile (blank = default)"));
        let aws_region = cx.new(|cx| InputState::new(window, cx).placeholder("Region e.g. us-east-1 (optional)"));
        let conn_name = cx.new(|cx| InputState::new(window, cx).placeholder("Connection name (e.g. Prod Cloud SQL)"));
        let target_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("project:region:instance (Cloud SQL)")
        });
        let db_host_input = cx.new(|cx| InputState::new(window, cx).placeholder("DB host (for SOCKS5, e.g. 10.0.1.5)"));
        let db_port_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("5432");
            s.set_value("5432", window, cx);
            s
        });
        let db_user_input = cx.new(|cx| InputState::new(window, cx).placeholder("DB username"));
        let db_name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Default database (optional)"));
        let local_or_proxy_port = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("15432");
            s.set_value("15432", window, cx);
            s
        });

        Self {
            tab: CloudTab::AwsRds,
            store,
            aws_profile,
            aws_region,
            use_iam_auth: true,
            discovered: Vec::new(),
            preset: TunnelPreset::CloudSql,
            preset_engine: EngineKind::Postgres,
            conn_name,
            target_input,
            db_host_input,
            db_port_input,
            db_user_input,
            db_name_input,
            local_or_proxy_port,
            busy: false,
            status: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn discover_rds(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let profile = self.aws_profile.read(cx).value().trim().to_string();
        let region = self.aws_region.read(cx).value().trim().to_string();
        self.busy = true;
        self.status = Some((false, "Querying AWS RDS…".into()));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let p = (!profile.is_empty()).then_some(profile.as_str());
                    let r = (!region.is_empty()).then_some(region.as_str());
                    discover_aws_rds_instances(p, r)
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match res {
                    Ok(list) => {
                        let count = list.len();
                        d.discovered = list.into_iter().map(|i| (i, true)).collect();
                        d.status = Some((
                            false,
                            if count == 0 {
                                "No supported RDS/Aurora instances found in this profile/region".into()
                            } else {
                                format!("Discovered {count} RDS/Aurora instance(s)")
                            },
                        ));
                    }
                    Err(err) => {
                        d.status = Some((true, err.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn import_selected_rds(&mut self, cx: &mut Context<Self>) {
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
        self.busy = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let count = selected.len();
                    for inst in selected {
                        let iam = use_iam && inst.iam_auth_enabled;
                        let cfg = inst.to_connection_config(iam, profile.clone());
                        store
                            .save(cfg, ResolvedSecrets::default())
                            .map_err(|e| e.to_string())?;
                    }
                    Ok::<usize, String>(count)
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match res {
                    Ok(n) => {
                        d.status = Some((false, format!("Imported {n} AWS RDS connection(s)")));
                        cx.emit(CloudDiscoveryEvent::ConnectionsChanged);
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

    fn create_tunnel_connection(&mut self, cx: &mut Context<Self>) {
        let name = self.conn_name.read(cx).value().trim().to_string();
        let target = self.target_input.read(cx).value().trim().to_string();
        let db_host = self.db_host_input.read(cx).value().trim().to_string();
        let db_port: u16 = self
            .db_port_input
            .read(cx)
            .value()
            .trim()
            .parse()
            .unwrap_or(5432);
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
            self.status = Some((true, "Enter a connection name and target/proxy address".into()));
            cx.notify();
            return;
        }

        let mut cfg = ConnectionConfig::new(name.clone(), self.preset_engine, EnvTag::Staging);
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
                    self.status = Some((true, "Enter the target database host for SOCKS5".into()));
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
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    store
                        .save(cfg, ResolvedSecrets::default())
                        .map_err(|e| e.to_string())
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match res {
                    Ok(_) => {
                        d.status = Some((false, format!("Created connection '{name}'")));
                        cx.emit(CloudDiscoveryEvent::ConnectionsChanged);
                    }
                    Err(err) => d.status = Some((true, err)),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for CloudDiscoveryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, false, false);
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
                    .on_click(cx.listener(|this, idx: &usize, _, cx| {
                        this.tab = if *idx == 0 {
                            CloudTab::AwsRds
                        } else {
                            CloudTab::CloudTunnels
                        };
                        this.status = None;
                        cx.notify();
                    }))
                    .child(Tab::new().label("AWS RDS & IAM"))
                    .child(Tab::new().label("Cloud SQL · Cloudflare · SOCKS5")),
            );

        let content = match self.tab {
            CloudTab::AwsRds => {
                let any_selected = self.discovered.iter().any(|(_, c)| *c);
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.aws_profile).small()))
                            .child(div().flex_1().child(Input::new(&self.aws_region).small())),
                    )
                    .child(
                        Checkbox::new("cloud-rds-iam")
                            .label("Enable AWS IAM SigV4 token auth for IAM-enabled instances")
                            .checked(self.use_iam_auth)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.use_iam_auth = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(
                                primary_button(
                                    "cloud-discover-rds",
                                    "Discover RDS / Aurora",
                                    Some(IconName::Search),
                                )
                                .small()
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.discover_rds(cx);
                                })),
                            )
                            .when(any_selected, |d| {
                                d.child(
                                    ghost_button(
                                        "cloud-import-rds",
                                        "Import Selected",
                                        Some(IconName::Import),
                                    )
                                    .small()
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.import_selected_rds(cx);
                                    })),
                                )
                            }),
                    )
                    .when(!self.discovered.is_empty(), |d| {
                        d.child(section_label(
                            "Discovered instances",
                            Some(self.discovered.len()),
                            cx,
                        ))
                        .children(self.discovered.iter().enumerate().map(|(idx, (inst, checked))| {
                            div()
                                .id(("rds-inst", idx))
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
                                    Checkbox::new(SharedString::from(format!("rds-chk-{idx}")))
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
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(p.text))
                                                .child(inst.identifier.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(rgb(p.muted))
                                                .truncate()
                                                .child(format!("{}:{} · {}", inst.host, inst.port, inst.region)),
                                        ),
                                )
                                .when(inst.iam_auth_enabled, |r| {
                                    r.child(pill("IAM", None, p.success, with_alpha(p.success, 0.14)))
                                })
                        }))
                    })
                    .into_any_element()
            }
            CloudTab::CloudTunnels => div()
                .flex()
                .flex_col()
                .gap_2p5()
                .p_4()
                .child(
                    div().flex().flex_wrap().gap_1p5().children(
                        TunnelPreset::ALL.into_iter().map(|preset| {
                            ghost_button(
                                SharedString::from(format!("tunnel-preset-{}", preset.label())),
                                preset.label(),
                                None,
                            )
                            .xsmall()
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
                                        ("127.0.0.1 (SOCKS5 proxy host)", "1080")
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
                            .xsmall()
                            .selected(self.preset_engine == eng)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.preset_engine = eng;
                                cx.notify();
                            }))
                        }),
                    ),
                )
                .child(Input::new(&self.conn_name).small())
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.target_input).small()))
                        .child(div().w(px(90.)).child(Input::new(&self.local_or_proxy_port).small())),
                )
                .when(self.preset == TunnelPreset::Socks5, |d| {
                    d.child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.db_host_input).small()))
                            .child(div().w(px(90.)).child(Input::new(&self.db_port_input).small())),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.db_user_input).small()))
                        .child(div().flex_1().child(Input::new(&self.db_name_input).small())),
                )
                .child(
                    div().flex().child(
                        primary_button(
                            "cloud-create-tunnel-conn",
                            "Create Connection",
                            Some(IconName::Plus),
                        )
                        .small()
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.create_tunnel_connection(cx);
                        })),
                    ),
                )
                .into_any_element(),
        };

        let body = div()
            .id("cloud-discovery-body")
            .max_h(px(450.))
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

        let footer_right = ghost_button("cloud-discovery-close", "Close", None)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(CloudDiscoveryEvent::Closed)));

        let weak = cx.entity().downgrade();
        modal_shell(
            "cloud-discovery-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                let _ = weak.update(cx, |_, cx| cx.emit(CloudDiscoveryEvent::Closed));
            },
            "Cloud Auth & RDS Discovery",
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
