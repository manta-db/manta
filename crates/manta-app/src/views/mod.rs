//! Views shown inside the panes.

/// Emitted by views whose modals are hoisted to [`crate::panes::Shell`] when a
/// hoisted dialog opens, closes, or changes running state.
pub struct HoistedModalChanged;

pub mod agent_tab;
pub mod approval_drawer;
pub mod backup_restore_dialog;
pub mod cell_inspector;
pub mod chart_panel;
pub mod cloud_discovery_dialog;
pub mod command_palette;
pub mod compare_sync;
pub mod confirm_dialog;
pub mod connection_form;
pub mod connection_hub;
pub mod connection_import_dialog;
pub mod data_file_view;
pub mod data_grid;
pub mod data_rewind_dialog;
pub mod engine_picker;
pub mod er_diagram;
pub mod export_controller;
pub mod export_dialog;
pub mod export_status;
pub mod filter_bar;
pub mod fk_peek;
pub mod history_drawer;
pub mod import_dialog;
pub mod import_sql_dialog;
pub mod import_status;
pub mod inline_picker;
pub mod manta_bundle_dialog;
pub mod map_panel;
pub mod plan_panel;
pub mod plus_menu;
pub mod pro_gate;
pub mod profiles_dialog;
pub mod query_editor;
pub mod result_grid;
pub mod right_dock;
pub mod routine_view;
pub mod schema_inspector;
pub mod server_dashboard;
pub mod settings_page;
pub mod shell_slot;
pub mod shortcuts_dialog;
pub mod status_bar;
pub mod structure_editor;
pub mod tabular_grid;
pub mod transfer_dialog;
pub mod star_card;
pub mod update_card;
pub mod usage_bar;
pub mod window_frame;
