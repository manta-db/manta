//! Modal dialog for `.manta` connection export/import (plain Git-safe or AES-256-GCM
//! encrypted) and Linked Connection Folder team sync.

use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use manta_app::manta_bundle::{
    export_encrypted_manta, export_plain_manta, import_manta_str, is_encrypted_manta,
    sync_linked_connection_folder,
};
use manta_app::ui::chrome::{ModalKind, modal_shell, modal_spec};
use manta_app::ui::components::{ghost_button, icon_button, primary_button, section_label};
use manta_app::ui::theme_runtime::{current_ui_prefs, palette, save_ui_prefs};
use manta_core::connection::ConnectionConfig;
use manta_drivers::store::ConnectionStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleTab {
    Export,
    Import,
    LinkedFolders,
}

pub enum MantaBundleEvent {
    ConnectionsChanged,
    Closed,
}

impl EventEmitter<MantaBundleEvent> for MantaBundleDialog {}

pub struct MantaBundleDialog {
    tab: BundleTab,
    store: Arc<ConnectionStore>,
    connections: Vec<ConnectionConfig>,
    encrypt_export: bool,
    export_passphrase: Entity<InputState>,
    import_path: Option<PathBuf>,
    import_content: Option<String>,
    import_encrypted: bool,
    import_passphrase: Entity<InputState>,
    linked_folders: Vec<PathBuf>,
    busy: bool,
    status: Option<(bool, String)>,
    focus: FocusHandle,
}

impl MantaBundleDialog {
    pub fn new(
        store: Arc<ConnectionStore>,
        connections: Vec<ConnectionConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let export_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Passphrase for AES-256-GCM encryption")
                .masked(true)
        });
        let import_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Passphrase to decrypt .manta file")
                .masked(true)
        });
        let linked_folders = current_ui_prefs(cx).linked_connection_folders;
        Self {
            tab: BundleTab::Export,
            store,
            connections,
            encrypt_export: false,
            export_passphrase,
            import_path: None,
            import_content: None,
            import_encrypted: false,
            import_passphrase,
            linked_folders,
            busy: false,
            status: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    fn export_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.connections.is_empty() {
            return;
        }
        let encrypt = self.encrypt_export;
        let pass = self.export_passphrase.read(cx).value().to_string();
        if encrypt && pass.trim().is_empty() {
            self.status = Some((true, "Enter a passphrase to encrypt the export".into()));
            cx.notify();
            return;
        }
        let default_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let default_name = if encrypt {
            "connections.encrypted.manta"
        } else {
            "connections.manta"
        };
        let rx = cx.prompt_for_new_path(&default_dir, Some(default_name));
        let store = self.store.clone();
        let conns = self.connections.clone();
        self.busy = true;
        self.status = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                let _ = this.update(cx, |d, cx| {
                    d.busy = false;
                    cx.notify();
                });
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let payload = if encrypt {
                        let mut entries = Vec::with_capacity(conns.len());
                        for c in conns {
                            let sec = store.resolve_secrets(&c.id).ok();
                            entries.push((c, sec));
                        }
                        export_encrypted_manta(&entries, &pass)?
                    } else {
                        export_plain_manta(&conns)?
                    };
                    std::fs::write(&path, payload).map_err(|e| e.to_string())?;
                    Ok::<PathBuf, String>(path)
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match result {
                    Ok(p) => {
                        d.status = Some((
                            false,
                            format!(
                                "Exported {} connection(s) to {}",
                                d.connections.len(),
                                p.display()
                            ),
                        ));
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

    fn pick_import_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select a .manta connection bundle".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read = cx
                .background_executor()
                .spawn({
                    let p = path.clone();
                    async move { std::fs::read_to_string(&p).map_err(|e| e.to_string()) }
                })
                .await;
            let _ = this.update(cx, |d, cx| match read {
                Ok(text) => {
                    d.import_encrypted = is_encrypted_manta(&text);
                    d.import_path = Some(path);
                    d.import_content = Some(text);
                    d.status = None;
                    cx.notify();
                }
                Err(err) => {
                    d.status = Some((true, format!("Could not read file: {err}")));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn run_import(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(content) = self.import_content.clone() else {
            self.status = Some((true, "Choose a .manta file first".into()));
            cx.notify();
            return;
        };
        let pass = if self.import_encrypted {
            Some(self.import_passphrase.read(cx).value().to_string())
        } else {
            None
        };
        let store = self.store.clone();
        self.busy = true;
        self.status = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let entries = import_manta_str(&content, pass.as_deref())?;
                    let count = entries.len();
                    for entry in entries {
                        store
                            .save(entry.config, entry.secrets.unwrap_or_default())
                            .map_err(|e| e.to_string())?;
                    }
                    Ok::<usize, String>(count)
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match res {
                    Ok(n) => {
                        d.status = Some((false, format!("Imported {n} connection(s)")));
                        cx.emit(MantaBundleEvent::ConnectionsChanged);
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

    fn add_linked_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Select a folder containing plain .manta files (e.g. Git repo)".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |d, cx| {
                if !d.linked_folders.contains(&folder) {
                    d.linked_folders.push(folder.clone());
                    let saved = d.linked_folders.clone();
                    save_ui_prefs(cx, move |p| p.linked_connection_folders = saved);
                }
                d.sync_folder(folder, cx);
            });
        })
        .detach();
    }

    fn remove_linked_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.linked_folders.retain(|f| f != &folder);
        let saved = self.linked_folders.clone();
        save_ui_prefs(cx, move |p| p.linked_connection_folders = saved);
        cx.notify();
    }

    fn sync_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let store = self.store.clone();
        self.busy = true;
        self.status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sync_linked_connection_folder(&folder, &store) })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy = false;
                match res {
                    Ok(rep) => {
                        let warn = if rep.warnings.is_empty() {
                            String::new()
                        } else {
                            format!(" ({} warning(s))", rep.warnings.len())
                        };
                        d.status = Some((
                            false,
                            format!(
                                "Synced {} file(s): {} added, {} updated{warn}",
                                rep.files_scanned, rep.added, rep.updated
                            ),
                        ));
                        if rep.added > 0 || rep.updated > 0 {
                            cx.emit(MantaBundleEvent::ConnectionsChanged);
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
}

impl Render for MantaBundleDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette(cx);
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, false, false);
        let selected_idx = match self.tab {
            BundleTab::Export => 0,
            BundleTab::Import => 1,
            BundleTab::LinkedFolders => 2,
        };

        let tabs = div()
            .px_4()
            .pt_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                TabBar::new("manta-bundle-tabs")
                    .selected_index(selected_idx)
                    .on_click(cx.listener(|this, idx: &usize, _, cx| {
                        this.tab = match idx {
                            0 => BundleTab::Export,
                            1 => BundleTab::Import,
                            _ => BundleTab::LinkedFolders,
                        };
                        this.status = None;
                        cx.notify();
                    }))
                    .child(Tab::new().label("Export .manta"))
                    .child(Tab::new().label("Import .manta"))
                    .child(Tab::new().label("Linked Folders")),
            );

        let content = match self.tab {
            BundleTab::Export => div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(p.text))
                        .child(format!(
                            "Export {} saved connection(s) as a portable .manta file.",
                            self.connections.len()
                        )),
                )
                .child(
                    Checkbox::new("manta-bundle-encrypt")
                        .label("Encrypt with AES-256-GCM (includes passwords & SSH keys)")
                        .checked(self.encrypt_export)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.encrypt_export = *checked;
                            cx.notify();
                        })),
                )
                .when(!self.encrypt_export, |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(rgb(p.muted))
                            .child("Plain .manta strips all local keyring references — safe to commit to Git."),
                    )
                })
                .when(self.encrypt_export, |d| {
                    d.child(Input::new(&self.export_passphrase).small())
                })
                .child(
                    div().flex().child(
                        primary_button("manta-bundle-export-btn", "Save .manta File…", Some(IconName::Download))
                            .disabled(self.busy || self.connections.is_empty())
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.export_now(window, cx);
                            })),
                    ),
                )
                .into_any_element(),
            BundleTab::Import => div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            ghost_button("manta-bundle-browse", "Choose .manta File…", Some(IconName::Folder))
                                .small()
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.pick_import_file(window, cx);
                                })),
                        )
                        .when_some(self.import_path.clone(), |d, path| {
                            d.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(rgb(p.muted))
                                    .child(path.display().to_string()),
                            )
                        }),
                )
                .when(self.import_encrypted, |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(p.warning))
                                    .child("Encrypted AES-256-GCM bundle detected — enter passphrase:"),
                            )
                            .child(Input::new(&self.import_passphrase).small()),
                    )
                })
                .child(
                    div().flex().child(
                        primary_button("manta-bundle-import-btn", "Import Connections", Some(IconName::Import))
                            .disabled(self.busy || self.import_content.is_none())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.run_import(cx);
                            })),
                    ),
                )
                .into_any_element(),
            BundleTab::LinkedFolders => div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(p.muted))
                        .child("Link a Git or shared folder containing plain .manta files. Manta syncs team connections automatically while keeping your local passwords intact."),
                )
                .child(
                    div().flex().child(
                        primary_button("manta-link-folder-add", "Add Linked Folder…", Some(IconName::Folder))
                            .small()
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.add_linked_folder(window, cx);
                            })),
                    ),
                )
                .child(section_label("Linked folders", Some(self.linked_folders.len()), cx))
                .children(self.linked_folders.iter().enumerate().map(|(idx, folder)| {
                    let sync_path = folder.clone();
                    let rm_path = folder.clone();
                    div()
                        .id(("linked-conn-folder", idx))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(Icon::new(IconName::Folder).size(px(13.)).text_color(rgb(p.accent)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(rgb(p.text))
                                .child(folder.display().to_string()),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("sync-linked-folder-{idx}")),
                                IconName::RefreshCw,
                                "Sync now",
                            )
                            .xsmall()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.sync_folder(sync_path.clone(), cx);
                            })),
                        )
                        .child(
                            icon_button(
                                SharedString::from(format!("rm-linked-folder-{idx}")),
                                IconName::Trash,
                                "Unlink folder",
                            )
                            .xsmall()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.remove_linked_folder(rm_path.clone(), cx);
                            })),
                        )
                }))
                .into_any_element(),
        };

        let body = div()
            .min_h(px(280.))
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

        let footer_right = ghost_button("manta-bundle-close", "Close", None)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(MantaBundleEvent::Closed)));

        let weak = cx.entity().downgrade();
        modal_shell(
            "manta-bundle-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                let _ = weak.update(cx, |_, cx| cx.emit(MantaBundleEvent::Closed));
            },
            "Team Sync & .manta Bundles",
            None,
            body,
            None,
            footer_right,
            cx,
        )
        .track_focus(&self.focus)
        .focus_trap("manta-bundle-dialog", &self.focus)
    }
}
