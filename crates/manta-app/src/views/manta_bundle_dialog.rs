//! Modal dialog for `.manta` connection export/import (plain Git-safe or AES-256-GCM
//! encrypted) and Linked Connection Folder team sync.

use manta_app::i18n::tr;
use manta_app::trf;
use manta_app::ui::chrome::CornerExt as _;
use manta_app::ui::components::{InputSize, MantaInputExt as _, checkbox_sized};
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use crate::views::pro_gate::{pro_badge, pro_gate_panel};
use manta_app::license::{ProFeature, is_pro};
use manta_app::manta_bundle::{
    BundleEntry, classify_bundle_duplicates, export_encrypted_manta, export_plain_manta,
    import_manta_str, is_encrypted_manta, strip_secret_refs, sync_linked_connection_folder,
};
use manta_app::ui::chrome::{ModalKind, TypeStyleExt as _, modal_shell, modal_spec, ui_rem};
use manta_app::ui::button::ButtonSize;
use manta_app::ui::components::{
    danger_button, engine_badge, ghost_button, icon_button, pill, primary_button, section_label,
};
use manta_app::ui::theme_runtime::{current_ui_prefs, palette, save_ui_prefs, with_alpha};
use manta_app::ui::tokens::TypeRole;
use manta_core::connection::{ConnectionConfig, ResolvedSecrets};
use manta_drivers::store::{ConnectionStore, SecretEdit, SecretEdits};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleTab {
    Export,
    Import,
    LinkedFolders,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BusyAction {
    Export,
    Unlock,
    Import,
    Sync,
}

pub enum MantaBundleEvent {
    /// The ids are of connections that were overwritten, with their secrets.
    ConnectionsChanged(Vec<String>),
    Closed,
    /// "Enter license key" was clicked; the shell closes the dialog and opens Settings.
    OpenLicense,
}

impl EventEmitter<MantaBundleEvent> for MantaBundleDialog {}

impl MantaBundleDialog {
    fn open_license(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(MantaBundleEvent::OpenLicense);
    }
}

pub struct MantaBundleDialog {
    tab: BundleTab,
    store: Arc<ConnectionStore>,
    connections: Vec<ConnectionConfig>,
    export_selected: Vec<bool>,
    encrypt_export: bool,
    export_passphrase: Entity<InputState>,
    export_passphrase_confirm: Entity<InputState>,
    import_path: Option<PathBuf>,
    import_content: Option<String>,
    import_encrypted: bool,
    import_passphrase: Entity<InputState>,
    import_preview: Option<Vec<(BundleEntry, Option<String>)>>,
    overwrite_duplicates: bool,
    linked_folders: Vec<PathBuf>,
    confirm_unlink: Option<PathBuf>,
    sync_warnings: Vec<String>,
    busy_action: Option<BusyAction>,
    status: Option<(bool, String)>,
    focus: FocusHandle,
}

fn secret_edits_from_resolved(sec: &ResolvedSecrets) -> SecretEdits {
    let opt = |v: &Option<String>| match v {
        Some(s) => SecretEdit::Set(s.clone()),
        None => SecretEdit::Keep,
    };
    SecretEdits {
        password: opt(&sec.password),
        sqlcipher_key: opt(&sec.sqlcipher_key),
        ssh_password: opt(&sec.ssh_password),
        ssh_passphrase: opt(&sec.ssh_passphrase),
        jump_ssh_password: opt(&sec.jump_ssh_password),
        jump_ssh_passphrase: opt(&sec.jump_ssh_passphrase),
        tls_client_key_pem: opt(&sec.tls_client_key_pem),
        ..Default::default()
    }
}

impl MantaBundleDialog {
    pub fn new(
        store: Arc<ConnectionStore>,
        connections: Vec<ConnectionConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let export_selected = vec![true; connections.len()];
        let export_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Passphrase for AES-256-GCM encryption"))
                .masked(true)
        });
        let export_passphrase_confirm = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Confirm passphrase"))
                .masked(true)
        });
        let import_passphrase = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Passphrase to decrypt .manta file"))
                .masked(true)
        });
        let linked_folders = current_ui_prefs(cx).linked_connection_folders;
        Self {
            tab: BundleTab::Export,
            store,
            connections,
            export_selected,
            encrypt_export: false,
            export_passphrase,
            export_passphrase_confirm,
            import_path: None,
            import_content: None,
            import_encrypted: false,
            import_passphrase,
            import_preview: None,
            overwrite_duplicates: false,
            linked_folders,
            confirm_unlink: None,
            sync_warnings: Vec::new(),
            busy_action: None,
            status: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub fn is_busy(&self) -> bool {
        self.busy_action.is_some()
    }

    fn export_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let selected: Vec<ConnectionConfig> = self
            .connections
            .iter()
            .zip(self.export_selected.iter().copied())
            .filter(|&(_, sel)| sel)
            .map(|(c, _)| c.clone())
            .collect();
        if selected.is_empty() {
            self.status = Some((true, tr("Select at least one connection to export").into()));
            cx.notify();
            return;
        }
        if self.encrypt_export && !is_pro(cx) {
            self.status = Some((true, tr("Encrypted export requires Manta Pro").into()));
            cx.notify();
            return;
        }
        let encrypt = self.encrypt_export;
        let pass = self.export_passphrase.read(cx).value().to_string();
        if encrypt {
            if pass.trim().is_empty() {
                self.status = Some((true, tr("Enter a passphrase to encrypt the export").into()));
                cx.notify();
                return;
            }
            let confirm = self.export_passphrase_confirm.read(cx).value().to_string();
            if pass != confirm {
                self.status = Some((true, tr("Passphrases do not match").into()));
                cx.notify();
                return;
            }
        }
        let default_dir = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let default_name = if encrypt {
            "connections.encrypted.manta"
        } else {
            "connections.manta"
        };
        let rx = cx.prompt_for_new_path(&default_dir, Some(default_name));
        let store = self.store.clone();
        let exported_count = selected.len();
        self.busy_action = Some(BusyAction::Export);
        self.status = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                let _ = this.update(cx, |d, cx| {
                    d.busy_action = None;
                    cx.notify();
                });
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let payload = if encrypt {
                        let mut entries = Vec::with_capacity(selected.len());
                        for c in selected {
                            let sec = store.resolve_secrets(&c.id).ok();
                            entries.push((c, sec));
                        }
                        export_encrypted_manta(&entries, &pass)?
                    } else {
                        export_plain_manta(&selected)?
                    };
                    std::fs::write(&path, payload).map_err(|e| e.to_string())?;
                    Ok::<PathBuf, String>(path)
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy_action = None;
                match result {
                    Ok(p) => {
                        d.status = Some((
                            false,
                            trf!("Exported {count} connection(s) to {path}", count = exported_count, path = p.display()),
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
        if self.is_busy() {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("Select a .manta connection bundle").into()),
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
            let _ = this.update_in(cx, |d, window, cx| match read {
                Ok(text) => {
                    let encrypted = is_encrypted_manta(&text);
                    d.import_encrypted = encrypted;
                    d.import_path = Some(path);
                    d.import_content = Some(text.clone());
                    d.import_preview = None;
                    d.import_passphrase
                        .update(cx, |s, cx| s.set_value("", window, cx));
                    d.status = None;
                    if !encrypted {
                        match import_manta_str(&text, None) {
                            Ok(entries) => {
                                let existing = d.store.list().unwrap_or_else(|_| d.connections.clone());
                                let incoming: Vec<ConnectionConfig> =
                                    entries.iter().map(|e| e.config.clone()).collect();
                                let dups = classify_bundle_duplicates(&incoming, &existing);
                                d.import_preview = Some(entries.into_iter().zip(dups).collect());
                            }
                            Err(err) => {
                                d.status = Some((true, err));
                            }
                        }
                    } else {
                        d.import_passphrase
                            .read(cx)
                            .focus_handle(cx)
                            .focus(window, cx);
                    }
                    cx.notify();
                }
                Err(err) => {
                    d.status = Some((true, trf!("Could not read file: {err}", err = err)));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn unlock_preview(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(content) = self.import_content.clone() else {
            return;
        };
        let pass = self.import_passphrase.read(cx).value().to_string();
        if pass.is_empty() {
            self.status = Some((true, tr("Enter the passphrase to unlock this bundle").into()));
            cx.notify();
            return;
        }
        let store = self.store.clone();
        self.busy_action = Some(BusyAction::Unlock);
        self.status = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let entries = import_manta_str(&content, Some(&pass))?;
                    let existing = store.list().unwrap_or_default();
                    let incoming: Vec<ConnectionConfig> =
                        entries.iter().map(|e| e.config.clone()).collect();
                    let dups = classify_bundle_duplicates(&incoming, &existing);
                    Ok::<Vec<(BundleEntry, Option<String>)>, String>(
                        entries.into_iter().zip(dups).collect(),
                    )
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy_action = None;
                match res {
                    Ok(preview) => {
                        let n = preview.len();
                        d.import_preview = Some(preview);
                        d.status = Some((false, trf!("Unlocked {count} connection(s) — review and import", count = n)));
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

    fn run_import(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(preview) = self.import_preview.clone() else {
            self.status = Some((true, tr("Preview a .manta bundle first").into()));
            cx.notify();
            return;
        };
        let overwrite = self.overwrite_duplicates;
        let store = self.store.clone();
        self.busy_action = Some(BusyAction::Import);
        self.status = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut existing = store.list().map_err(|e| (e.to_string(), Vec::new()))?;
                    let mut added = 0usize;
                    let mut updated = Vec::new();
                    let mut skipped = 0usize;
                    for (entry, dup_id) in preview {
                        if let Some(existing_id) = dup_id {
                            if !overwrite {
                                skipped += 1;
                                continue;
                            }
                            if let Some(pos) = existing.iter().position(|c| c.id == existing_id) {
                                let prev = &existing[pos];
                                let mut merged = strip_secret_refs(&entry.config);
                                merged.id = prev.id.clone();
                                merged.secret_ref = prev.secret_ref.clone();
                                merged.tls.client_key_secret_ref =
                                    prev.tls.client_key_secret_ref.clone();
                                if let (Some(new_ssh), Some(old_ssh)) =
                                    (merged.ssh.as_mut(), prev.ssh.as_ref())
                                {
                                    new_ssh.secret_ref = old_ssh.secret_ref.clone();
                                }
                                let edits = entry
                                    .secrets
                                    .as_ref()
                                    .map(secret_edits_from_resolved)
                                    .unwrap_or_default();
                                updated.push(existing_id);
                                let saved = store
                                    .update(merged, edits)
                                    .map_err(|e| (e.to_string(), updated.clone()))?;
                                existing[pos] = saved;
                                continue;
                            }
                        }
                        let saved = store
                            .save(entry.config, entry.secrets.unwrap_or_default())
                            .map_err(|e| (e.to_string(), updated.clone()))?;
                        existing.push(saved);
                        added += 1;
                    }
                    Ok((added, updated, skipped, existing))
                })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy_action = None;
                match res {
                    Ok((added, updated, skipped, existing)) => {
                        d.connections = existing;
                        d.export_selected = vec![true; d.connections.len()];
                        if let Some(prev) = &mut d.import_preview {
                            let incoming: Vec<ConnectionConfig> =
                                prev.iter().map(|(e, _)| e.config.clone()).collect();
                            let dups = classify_bundle_duplicates(&incoming, &d.connections);
                            for ((_, slot), dup) in prev.iter_mut().zip(dups) {
                                *slot = dup;
                            }
                        }
                        let mut parts = Vec::new();
                        if added > 0 {
                            parts.push(trf!("{count} added", count = added));
                        }
                        if !updated.is_empty() {
                            parts.push(trf!("{count} overwritten", count = updated.len()));
                        }
                        if skipped > 0 {
                            parts.push(trf!("{count} skipped", count = skipped));
                        }
                        let summary = if parts.is_empty() {
                            tr("No connections imported").into()
                        } else {
                            trf!("Import complete: {summary}", summary = parts.join(", "))
                        };
                        d.status = Some((false, summary));
                        if added > 0 || !updated.is_empty() {
                            cx.emit(MantaBundleEvent::ConnectionsChanged(updated));
                        }
                    }
                    Err((err, updated)) => {
                        d.status = Some((true, err));
                        // The connections before the one that failed are saved.
                        cx.emit(MantaBundleEvent::ConnectionsChanged(updated));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_linked_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || !is_pro(cx) {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr("Select a folder containing plain .manta files (e.g. Git repo)").into()),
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
        self.confirm_unlink = None;
        let saved = self.linked_folders.clone();
        save_ui_prefs(cx, move |p| p.linked_connection_folders = saved);
        self.status = Some((false, trf!("Unlinked {folder}", folder = folder.display())));
        cx.notify();
    }

    fn sync_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if self.is_busy() || !is_pro(cx) {
            return;
        }
        let store = self.store.clone();
        self.busy_action = Some(BusyAction::Sync);
        self.status = None;
        self.sync_warnings.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sync_linked_connection_folder(&folder, &store) })
                .await;
            let _ = this.update(cx, |d, cx| {
                d.busy_action = None;
                match res {
                    Ok(rep) => {
                        d.sync_warnings = rep.warnings;
                        let warn = if d.sync_warnings.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", trf!("{count} warning(s)", count = d.sync_warnings.len()))
                        };
                        d.status = Some((
                            false,
                            trf!(
                                "Synced {count} file(s): {added} added, {updated} updated",
                                count = rep.files_scanned,
                                added = rep.added,
                                updated = rep.updated
                            ) + &warn,
                        ));
                        if rep.added > 0 || rep.updated > 0 {
                            cx.emit(MantaBundleEvent::ConnectionsChanged(Vec::new()));
                        }
                    }
                    Err(err) => {
                        d.status = Some((true, err));
                        // The connections before the one that failed are saved.
                        cx.emit(MantaBundleEvent::ConnectionsChanged(Vec::new()));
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
        let busy = self.is_busy();
        let (size, policy, allow_esc) = modal_spec(ModalKind::Settings, busy, false);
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
                        this.confirm_unlink = None;
                        cx.notify();
                    }))
                    .child(Tab::new().label(tr("Export .manta")))
                    .child(Tab::new().label(tr("Import .manta")))
                    .child(Tab::new().label(if is_pro(cx) {
                        tr("Linked Folders")
                    } else {
                        tr("Linked Folders · Pro")
                    })),
            );

        let pro = is_pro(cx);
        let content = match self.tab {
            BundleTab::Export => {
                let selected_count = self.export_selected.iter().filter(|&&v| v).count();
                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .p_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .type_role(TypeRole::Body)
                                    .text_color(rgb(p.text))
                                    .child(trf!("Export {selected_count} of {count} saved connection(s) as a portable .manta file.", selected_count = selected_count, count = self.connections.len())),
                            )
                            .when(!self.connections.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .gap_1()
                                        .child(
                                            ghost_button("bundle-exp-all", tr("Select All"), None)
                                                .disabled(busy)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        this.export_selected.fill(true);
                                                        cx.notify();
                                                    },
                                                )),
                                        )
                                        .child(
                                            ghost_button("bundle-exp-none", tr("None"), None)
                                                .disabled(busy)
                                                .on_click(cx.listener(
                                                    |this, _: &ClickEvent, _, cx| {
                                                        this.export_selected.fill(false);
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                )
                            }),
                    )
                    .when(!self.connections.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .children(self.connections.iter().enumerate().map(|(idx, conn)| {
                                    let checked =
                                        self.export_selected.get(idx).copied().unwrap_or(false);
                                    div()
                                        .id(("bundle-exp-row", idx))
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
                                            checkbox_sized(Checkbox::new(SharedString::from(format!(
                                                "bundle-exp-chk-{idx}"
                                            ))))
                                            .checked(checked)
                                            .on_click(cx.listener(
                                                move |this, val: &bool, _, cx| {
                                                    if let Some(slot) =
                                                        this.export_selected.get_mut(idx)
                                                    {
                                                        *slot = *val;
                                                        cx.notify();
                                                    }
                                                },
                                            )),
                                        )
                                        .child(engine_badge(conn.engine, px(16.), cx))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .type_role(TypeRole::Body)
                                                .text_color(rgb(p.text))
                                                .child(conn.name.clone()),
                                        )
                                })),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                checkbox_sized(Checkbox::new("manta-bundle-encrypt"))
                                    .label(tr("Encrypt with AES-256-GCM (includes passwords & SSH keys)"))
                                    .checked(self.encrypt_export && pro)
                                    .disabled(!pro)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.encrypt_export = *checked;
                                        cx.notify();
                                    })),
                            )
                            .when(!pro, |d| d.child(pro_badge(cx))),
                    )
                    .when(!pro, |d| {
                        d.child(pro_gate_panel(ProFeature::EncryptedExport, Some(Self::open_license), cx))
                    })
                    .when(!(self.encrypt_export && pro), |d| {
                        d.child(
                            div()
                                .type_role(TypeRole::Secondary)
                                .text_color(rgb(p.muted))
                                .child(tr("Plain .manta strips all local keyring references — safe to commit to Git.")),
                        )
                    })
                    .when(self.encrypt_export && pro, |d| {
                        d.child(Input::new(&self.export_passphrase).manta_input(InputSize::Regular))
                            .child(
                                Input::new(&self.export_passphrase_confirm)
                                    .manta_input(InputSize::Regular),
                            )
                    })
                    .child(
                        div().flex().child(
                            primary_button(
                                "manta-bundle-export-btn",
                                trf!("Save .manta File ({selected_count})…", selected_count = selected_count),
                                Some(IconName::Download),
                            )
                            .loading(self.busy_action == Some(BusyAction::Export))
                            .disabled(busy || selected_count == 0)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.export_now(window, cx);
                            })),
                        ),
                    )
                    .into_any_element()
            }
            BundleTab::Import => {
                let preview_count = self.import_preview.as_ref().map_or(0, Vec::len);
                let dup_count = self.import_preview.as_ref().map_or(0, |list| {
                    list.iter().filter(|(_, dup)| dup.is_some()).count()
                });
                let new_count = preview_count.saturating_sub(dup_count);
                let importable_count = if self.overwrite_duplicates {
                    preview_count
                } else {
                    new_count
                };

                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .p_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                ghost_button(
                                    "manta-bundle-browse",
                                    tr("Choose .manta File…"),
                                    Some(IconName::Folder),
                                )
                                .disabled(busy)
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
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.muted))
                                        .child(path.display().to_string()),
                                )
                            }),
                    )
                    .when(self.import_encrypted && self.import_preview.is_none(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1p5()
                                .child(
                                    div()
                                        .type_role(TypeRole::Secondary)
                                        .text_color(rgb(p.warning))
                                        .child(tr("Encrypted AES-256-GCM bundle detected — enter passphrase to preview:")),
                                )
                                .child(
                                    Input::new(&self.import_passphrase)
                                        .manta_input(InputSize::Regular),
                                )
                                .child(
                                    div().flex().child(
                                        primary_button(
                                            "manta-bundle-unlock-btn",
                                            tr("Unlock & Preview"),
                                            Some(IconName::Check),
                                        )
                                        .loading(self.busy_action == Some(BusyAction::Unlock))
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.unlock_preview(cx);
                                        })),
                                    ),
                                ),
                        )
                    })
                    .when_some(self.import_preview.as_ref(), |d, list| {
                        d.child(section_label(
                            tr("Bundle preview"),
                            Some(list.len()),
                            cx,
                        ))
                        .children(list.iter().enumerate().map(|(idx, (entry, dup))| {
                            div()
                                .id(("bundle-imp-row", idx))
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_1()
                                .corner_md()
                                .bg(rgb(p.panel))
                                .border_1()
                                .border_color(rgb(p.border))
                                .child(engine_badge(entry.config.engine, px(16.), cx))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .type_role(TypeRole::Body)
                                        .text_color(rgb(p.text))
                                        .child(entry.config.name.clone()),
                                )
                                .when(entry.secrets.is_some(), |r| {
                                    r.child(pill(
                                        tr("Secrets"),
                                        None,
                                        p.accent,
                                        with_alpha(p.accent, 0.14),
                                    ))
                                })
                                .when(dup.is_some(), |r| {
                                    r.child(pill(
                                        tr("Exists"),
                                        None,
                                        p.warning,
                                        with_alpha(p.warning, 0.14),
                                    ))
                                })
                        }))
                        .when(dup_count > 0, |d| {
                            d.child(
                                checkbox_sized(Checkbox::new("manta-bundle-overwrite"))
                                    .label(trf!("Overwrite {count} matching connection(s) (unchecked skips duplicates)", count = dup_count))
                                    .checked(self.overwrite_duplicates)
                                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                        this.overwrite_duplicates = *checked;
                                        cx.notify();
                                    })),
                            )
                        })
                        .child(
                            div().flex().child(
                                primary_button(
                                    "manta-bundle-import-btn",
                                    trf!("Import {count} Connection(s)", count = importable_count),
                                    Some(IconName::Import),
                                )
                                .loading(self.busy_action == Some(BusyAction::Import))
                                .disabled(busy || importable_count == 0)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.run_import(cx);
                                })),
                            ),
                        )
                    })
                    .into_any_element()
            }
            BundleTab::LinkedFolders => div()
                .flex()
                .flex_col()
                .gap_2p5()
                .p_4()
                .when(!pro, |d| {
                    d.child(pro_gate_panel(ProFeature::LinkedFolders, Some(Self::open_license), cx))
                        .when(!self.linked_folders.is_empty(), |d| {
                            d.child(
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.muted))
                                    .child(trf!("{count} linked folder(s) saved. Sync resumes when Pro is active.", count = self.linked_folders.len())),
                            )
                        })
                })
                .when(pro, |d| d.child(
                    div()
                        .type_role(TypeRole::Secondary)
                        .text_color(rgb(p.muted))
                        .child(tr("Link a Git or shared folder containing plain .manta files. Manta syncs team connections automatically while keeping your local passwords intact.")),
                ))
                .when(pro, |d| d.child(
                    div().flex().child(
                        primary_button(
                            "manta-link-folder-add",
                            tr("Add Linked Folder…"),
                            Some(IconName::Folder),
                        )
                        .loading(self.busy_action == Some(BusyAction::Sync))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.add_linked_folder(window, cx);
                        })),
                    ),
                ))
                .child(section_label(
                    tr("Linked folders"),
                    Some(self.linked_folders.len()),
                    cx,
                ))
                .when(pro && self.linked_folders.is_empty(), |d| {
                    d.child(
                        div()
                            .py_3()
                            .type_role(TypeRole::Secondary)
                            .text_color(rgb(p.muted))
                            .child(tr("No linked folders yet. Add a folder containing plain .manta files to sync with your team.")),
                    )
                })
                .children(self.linked_folders.iter().enumerate().map(|(idx, folder)| {
                    let sync_path = folder.clone();
                    let rm_path = folder.clone();
                    let confirm_path = folder.clone();
                    let is_confirming = self.confirm_unlink.as_ref() == Some(folder);
                    div()
                        .id(("linked-conn-folder", idx))
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .px_2()
                        .py_1p5()
                        .corner_md()
                        .bg(rgb(p.panel))
                        .border_1()
                        .border_color(rgb(p.border))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(px(13.))
                                        .text_color(rgb(p.accent)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .type_role(TypeRole::Body)
                                        .text_color(rgb(p.text))
                                        .child(folder.display().to_string()),
                                )
                                .when(pro, |d| d.child(
                                    icon_button(
                                        SharedString::from(format!("sync-linked-folder-{idx}")),
                                        IconName::RefreshCw,
                                        tr("Sync now"),
                                    )
                                    .size(ButtonSize::IconSm)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.sync_folder(sync_path.clone(), cx);
                                    })),
                                ))
                                .child(
                                    icon_button(
                                        SharedString::from(format!("rm-linked-folder-{idx}")),
                                        IconName::Trash,
                                        tr("Unlink folder"),
                                    )
                                    .size(ButtonSize::IconSm)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.confirm_unlink = Some(rm_path.clone());
                                        cx.notify();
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
                                            .child(tr("Stop syncing this folder? (Existing connections stay saved)")),
                                    )
                                    .child(
                                        ghost_button(
                                            SharedString::from(format!("cancel-unlink-{idx}")),
                                            tr("Cancel"),
                                            None,
                                        )
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.confirm_unlink = None;
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        danger_button(
                                            SharedString::from(format!("confirm-unlink-{idx}")),
                                            tr("Unlink"),
                                            None,
                                        )
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                this.remove_linked_folder(confirm_path.clone(), cx);
                                            },
                                        )),
                                    ),
                            )
                        })
                }))
                .when(!self.sync_warnings.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .p_2()
                            .corner_md()
                            .bg(with_alpha(p.warning, 0.1))
                            .border_1()
                            .border_color(with_alpha(p.warning, 0.35))
                            .children(self.sync_warnings.iter().map(|w| {
                                div()
                                    .type_role(TypeRole::Secondary)
                                    .text_color(rgb(p.warning))
                                    .child(format!("• {w}"))
                            })),
                    )
                })
                .into_any_element(),
        };

        let body = div()
            .flex()
            .flex_col()
            .child(tabs)
            .child(
                div()
                    .id("manta-bundle-scroll")
                    .max_h(ui_rem(380.))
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

        let footer_right = ghost_button("manta-bundle-close", tr("Close"), None)
            .size(ButtonSize::Dialog)
            .disabled(busy)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if !this.is_busy() {
                    cx.emit(MantaBundleEvent::Closed);
                }
            }));

        let weak = cx.entity().downgrade();
        modal_shell(
            "manta-bundle-dialog",
            size,
            window.viewport_size(),
            policy,
            allow_esc,
            move |_, cx| {
                let _ = weak.update(cx, |d, cx| {
                    if !d.is_busy() {
                        cx.emit(MantaBundleEvent::Closed);
                    }
                });
            },
            tr("Team Sync & .manta Bundles"),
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
