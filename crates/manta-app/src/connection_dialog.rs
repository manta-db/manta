//! GPUI-free state of the connection dialog: the engine picker (step 1), the form's tabs
//! and their markers (step 2), and the Test connection runs.

use crate::i18n::tr;
use crate::trf;
use manta_core::MantaError;
use manta_core::connection::{AccessMode, EngineKind};
use manta_core::engine_spec::{ConnectionFormKind, EngineSpec};
use manta_drivers::manager::TestOutcome;

use crate::form::{
    ConnectionForm, EngineProfile, Field, FieldError, FormKind, TunnelMode, filter_profiles,
};

/// Step 1: the search text and the current tile (typing, arrows and clicks all move it).
#[derive(Debug, Default)]
pub struct Picker {
    query: String,
    current: Option<EngineKind>,
}

impl Picker {
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn current(&self) -> Option<EngineKind> {
        self.current
    }

    /// The tiles shown for the current search, in display order.
    pub fn visible(&self) -> Vec<&'static EngineProfile> {
        filter_profiles(&self.query)
    }

    /// A non-blank search makes its first match current (none when nothing matches); a
    /// blank one keeps the current tile.
    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        if !query.trim().is_empty() {
            self.current = self.visible().first().map(|p| p.engine);
        }
    }

    pub fn select(&mut self, engine: EngineKind) {
        self.current = Some(engine);
    }

    /// Moves the current tile by `delta` in display order, stopping at the ends. With no
    /// current tile, forward picks the first and backward the last.
    pub fn step(&mut self, delta: isize) {
        let visible = self.visible();
        let Some(last) = visible.len().checked_sub(1) else {
            return;
        };
        let index = match self
            .current
            .and_then(|c| visible.iter().position(|p| p.engine == c))
        {
            Some(i) => i.saturating_add_signed(delta).min(last),
            None if delta < 0 => last,
            None => 0,
        };
        self.current = Some(visible[index].engine);
    }

    /// Category headings are only worth showing when the tiles span several categories.
    pub fn show_headings(&self) -> bool {
        let visible = self.visible();
        visible
            .first()
            .is_some_and(|first| visible.iter().any(|p| p.category != first.category))
    }
}

/// A tab of the step 2 form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormTab {
    General,
    Ssh,
    Tls,
    Safety,
}

impl FormTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => tr("General"),
            Self::Ssh => tr("Tunnel"),
            Self::Tls => "TLS",
            Self::Safety => tr("Safety"),
        }
    }
}

/// The tabs of a form kind, in order.
pub fn tabs_for(kind: FormKind) -> &'static [FormTab] {
    match kind {
        FormKind::Server => &[
            FormTab::General,
            FormTab::Ssh,
            FormTab::Tls,
            FormTab::Safety,
        ],
        FormKind::File | FormKind::Cloud => &[FormTab::General, FormTab::Safety],
    }
}

/// The tabs for an [`EngineSpec`], derived purely from `spec.form_kind` and `spec.features`.
pub fn tabs_for_spec(spec: &EngineSpec) -> &'static [FormTab] {
    match (
        spec.form_kind,
        spec.features.supports_ssh_tunnel,
        spec.features.supports_tls,
    ) {
        (
            ConnectionFormKind::File | ConnectionFormKind::Server | ConnectionFormKind::Cloud(_),
            true,
            true,
        ) => &[
            FormTab::General,
            FormTab::Ssh,
            FormTab::Tls,
            FormTab::Safety,
        ],
        (
            ConnectionFormKind::File | ConnectionFormKind::Server | ConnectionFormKind::Cloud(_),
            true,
            false,
        ) => &[FormTab::General, FormTab::Ssh, FormTab::Safety],
        (
            ConnectionFormKind::File | ConnectionFormKind::Server | ConnectionFormKind::Cloud(_),
            false,
            true,
        ) => &[FormTab::General, FormTab::Tls, FormTab::Safety],
        (
            ConnectionFormKind::File | ConnectionFormKind::Server | ConnectionFormKind::Cloud(_),
            false,
            false,
        ) => &[FormTab::General, FormTab::Safety],
    }
}

/// The tabs for a specific engine, derived purely from `engine.spec()`.
pub fn tabs_for_engine(engine: EngineKind) -> &'static [FormTab] {
    tabs_for_spec(engine.spec())
}

/// The tab a field lives on.
pub fn field_tab(field: Field) -> FormTab {
    match field {
        Field::Name
        | Field::Host
        | Field::Port
        | Field::Database
        | Field::FilePath
        | Field::ExtraField(_)
        | Field::CloudField(_) => FormTab::General,
        Field::SshHost
        | Field::SshPort
        | Field::SshUsername
        | Field::SshKeyPath
        | Field::JumpHost
        | Field::JumpPort
        | Field::JumpUsername
        | Field::JumpKeyPath
        | Field::TunnelCommand
        | Field::TunnelLocalPort
        | Field::TunnelReadyTimeout => FormTab::Ssh,
        Field::TlsClientCert | Field::TlsClientKey => FormTab::Tls,
        Field::AgentQueryTimeout => FormTab::Safety,
    }
}

/// The dot on a tab: its feature is on, or one of its fields has an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMarker {
    None,
    On,
    Error,
}

pub fn tab_marker(form: &ConnectionForm, errors: &[FieldError], tab: FormTab) -> TabMarker {
    if errors.iter().any(|e| field_tab(e.field) == tab) {
        return TabMarker::Error;
    }
    let on = match tab {
        FormTab::General => false,
        FormTab::Ssh => {
            form.tunnel_mode != TunnelMode::Off
                || form.ssh_profile_id.is_some()
                || !form.socks5_host.trim().is_empty()
        }
        FormTab::Tls => form.tls_enabled,
        FormTab::Safety => {
            form.access_mode != AccessMode::ApprovalRequired || form.project_repo_path.is_some()
        }
    };
    if on { TabMarker::On } else { TabMarker::None }
}

/// The first tab (in tab order) holding an error.
pub fn first_error_tab(kind: FormKind, errors: &[FieldError]) -> Option<FormTab> {
    tabs_for(kind)
        .iter()
        .copied()
        .find(|&tab| errors.iter().any(|e| field_tab(e.field) == tab))
}

/// The first tab (in `spec`'s tab order) holding an error.
pub fn first_error_tab_for_spec(spec: &EngineSpec, errors: &[FieldError]) -> Option<FormTab> {
    tabs_for_spec(spec)
        .iter()
        .copied()
        .find(|&tab| errors.iter().any(|e| field_tab(e.field) == tab))
}

/// The first tab (in `engine`'s tab order) holding an error.
pub fn first_error_tab_for_engine(engine: EngineKind, errors: &[FieldError]) -> Option<FormTab> {
    first_error_tab_for_spec(engine.spec(), errors)
}

/// Which Test run may still show its result: starting a run or editing the form makes every
/// earlier run stale.
#[derive(Debug, Default)]
pub struct TestState {
    seq: u64,
    running: bool,
}

impl TestState {
    /// Starts a run; pass the returned number to [`Self::finish`].
    pub fn start(&mut self) -> u64 {
        self.seq += 1;
        self.running = true;
        self.seq
    }

    /// The form changed: a running test's result no longer applies.
    pub fn invalidate(&mut self) {
        self.seq += 1;
        self.running = false;
    }

    pub fn accepts(&self, seq: u64) -> bool {
        self.running && seq == self.seq
    }

    pub fn running(&self) -> bool {
        self.running
    }

    /// Run `seq` ended; true when its result should be shown.
    pub fn finish(&mut self, seq: u64) -> bool {
        let accepted = self.accepts(seq);
        if accepted {
            self.running = false;
        }
        accepted
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultTone {
    Success,
    Warning,
    Danger,
}

/// What the footer shows after a test. A line's text is whole: the footer shows its first
/// line and the full text on hover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestResult {
    Line(ResultTone, String),
    /// The SSH server's key is not trusted yet: offer Trust & retry.
    HostKey {
        host: String,
        port: u16,
        fingerprint: String,
        public_key_openssh: String,
    },
}

pub fn test_result(result: &manta_core::Result<TestOutcome>) -> TestResult {
    match result {
        Ok(TestOutcome::Connected { elapsed_ms: 0 }) => {
            TestResult::Line(ResultTone::Success, tr("✓ Connected · <1 ms").into())
        }
        Ok(TestOutcome::Connected { elapsed_ms }) => TestResult::Line(
            ResultTone::Success,
            trf!("✓ Connected · {elapsed_ms} ms", elapsed_ms = elapsed_ms),
        ),
        Ok(TestOutcome::FileMissing) => TestResult::Line(
            ResultTone::Warning,
            tr("File not found — it will be created when you first connect").into(),
        ),
        Err(MantaError::SshHostKeyUnknown {
            host,
            port,
            fingerprint,
            public_key_openssh,
        }) => TestResult::HostKey {
            host: host.clone(),
            port: *port,
            fingerprint: fingerprint.clone(),
            public_key_openssh: public_key_openssh.clone(),
        },
        Err(e) => TestResult::Line(ResultTone::Danger, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use manta_core::connection::EngineKind;

    #[test]
    fn tunnel_marker_active_for_ssh_profile_or_socks5() {
        let mut form = ConnectionForm::new(EngineKind::Postgres);
        assert_eq!(tab_marker(&form, &[], FormTab::Ssh), TabMarker::None);

        form.ssh_profile_id = Some("ssh-prof-1".into());
        assert_eq!(tab_marker(&form, &[], FormTab::Ssh), TabMarker::On);

        form.ssh_profile_id = None;
        form.socks5_host = "127.0.0.1".into();
        assert_eq!(tab_marker(&form, &[], FormTab::Ssh), TabMarker::On);
    }

    #[test]
    fn tabs_for_engine_derives_purely_from_engine_spec_features_and_form_kind() {
        use manta_core::driver::DataModel;
        use manta_core::engine_spec::{
            ClassifierKind, CloudAuthModeSpec, CloudFieldKind, CloudFieldSpec, CloudFormSpec,
            ConnectionFormKind, EngineCategory, EngineFeatures, EngineOptionsKind, EngineSpec,
            FilterSyntax, ReleaseStatus,
        };

        assert_eq!(
            tabs_for_engine(EngineKind::Sqlite),
            &[FormTab::General, FormTab::Ssh, FormTab::Safety]
        );
        assert_eq!(
            tabs_for_engine(EngineKind::DuckDb),
            &[FormTab::General, FormTab::Safety]
        );
        for &engine in EngineKind::ALL {
            let spec = engine.spec();
            if spec.form_kind == ConnectionFormKind::Server {
                assert_eq!(
                    tabs_for_engine(engine),
                    &[FormTab::General, FormTab::Ssh, FormTab::Tls, FormTab::Safety],
                    "{engine:?} should expose General, Ssh, Tls, Safety"
                );
            }
        }

        static SYNTH_FIELDS: &[CloudFieldSpec] = &[CloudFieldSpec {
            id: "account",
            label: "Account",
            placeholder: "xy123",
            help: None,
            kind: CloudFieldKind::Text,
            required: true,
            default_value: None,
            file_picker: false,
        }];
        static SYNTH_MODES: &[CloudAuthModeSpec] = &[CloudAuthModeSpec {
            id: "pat",
            label: "PAT",
            visible_fields: &["account"],
            required_fields: &[],
            uses_interactive_oauth: false,
            description: None,
        }];
        static CLOUD_NO_TUNNEL_NO_TLS: CloudFormSpec = CloudFormSpec {
            fields: SYNTH_FIELDS,
            auth_modes: SYNTH_MODES,
            supports_tunnel: false,
        };
        static CLOUD_WITH_TUNNEL: CloudFormSpec = CloudFormSpec {
            fields: SYNTH_FIELDS,
            auth_modes: SYNTH_MODES,
            supports_tunnel: true,
        };

        let make_cloud_spec = |cloud: &'static CloudFormSpec, ssh: bool, tls: bool| EngineSpec {
            kind: EngineKind::Postgres,
            release_status: ReleaseStatus::ReleaseComplete,
            label: "Synthetic Cloud",
            short_badge: "SC",
            category: EngineCategory::Analytics,
            aliases: &["sc"],
            data_model: DataModel::Tabular,
            classifier: ClassifierKind::Sql,
            form_kind: ConnectionFormKind::Cloud(cloud),
            default_port: Some(443),
            default_host: None,
            implicit_default_database: None,
            uses_schema_namespace: false,
            default_schema: None,
            url_schemes: &["sc"],
            filter_syntax: FilterSyntax::SqlWhere,
            sql: None,
            server_extra_fields: &[],
            options_kind: EngineOptionsKind::None,
            kv_topologies: &[],
            features: EngineFeatures {
                supports_ddl_editor: false,
                supports_schema_sync: false,
                supports_row_sync: false,
                supports_explain: false,
                supports_explain_analyze: false,
                supports_sessions: false,
                supports_users_roles: false,
                supports_maintenance: false,
                supports_backup_restore: false,
                supports_interactive_cli: false,
                supports_sql_import: false,
                supports_transfer: false,
                supports_tls: tls,
                supports_ssh_tunnel: ssh,
                supports_aws_iam: false,
                supports_file_encryption: false,
            },
        };

        assert_eq!(
            tabs_for_spec(&make_cloud_spec(&CLOUD_NO_TUNNEL_NO_TLS, false, false)),
            &[FormTab::General, FormTab::Safety]
        );
        assert_eq!(
            tabs_for_spec(&make_cloud_spec(&CLOUD_WITH_TUNNEL, true, false)),
            &[FormTab::General, FormTab::Ssh, FormTab::Safety]
        );
        assert_eq!(
            tabs_for_spec(&make_cloud_spec(&CLOUD_NO_TUNNEL_NO_TLS, false, true)),
            &[FormTab::General, FormTab::Tls, FormTab::Safety]
        );
        let full_cloud = make_cloud_spec(&CLOUD_WITH_TUNNEL, true, true);
        assert_eq!(
            tabs_for_spec(&full_cloud),
            &[FormTab::General, FormTab::Ssh, FormTab::Tls, FormTab::Safety]
        );
        assert_eq!(
            first_error_tab_for_spec(
                &full_cloud,
                &[FieldError {
                    field: Field::CloudField("account"),
                    message: "required".into(),
                }],
            ),
            Some(FormTab::General)
        );
        assert_eq!(
            first_error_tab_for_spec(
                EngineKind::ClickHouse.spec(),
                &[FieldError {
                    field: Field::ExtraField("native_port"),
                    message: "bad port".into(),
                }],
            ),
            Some(FormTab::General)
        );
        assert_eq!(
            first_error_tab_for_spec(
                EngineKind::Sqlite.spec(),
                &[FieldError {
                    field: Field::SshHost,
                    message: "required".into(),
                }],
            ),
            Some(FormTab::Ssh)
        );
    }
}
