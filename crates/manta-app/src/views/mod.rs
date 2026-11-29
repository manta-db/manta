//! Views shown inside the panes.

pub mod agent_tab;
pub mod approval_drawer;
pub mod command_palette;
pub mod confirm_dialog;
pub mod connection_form;
pub mod data_grid;
pub mod engine_picker;
pub mod export_controller;
pub mod export_dialog;
pub mod export_status;
pub mod fk_peek;
pub mod history_drawer;
pub mod plan_panel;
pub mod plus_menu;
pub mod query_editor;
pub mod result_grid;
pub mod schema_inspector;
#[allow(dead_code)] // TODO(Task 7): remove once StructureEditor is wired into TableView and Shell.
pub mod structure_editor;
pub mod tabular_grid;
pub mod title_bar;
