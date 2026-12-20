//! Scope gating for MCP tool visibility and authorization.
//!
//! Default tutoring mode holds ONLY `tutor` scope: `tools/list` exposes the exact 5 T5 tools
//! (`express`, `find`, `look`, `read`, `record`) and physically OMITS all `app_*` and
//! `didactum_command` tools.
//! - `app:control` unlocks typed `app_*` operational tools.
//! - `kiosk:admin` (combined with `app:control`) unlocks `app_kiosk` and the `didactum_command`
//!   escape hatch.

use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Core tutoring tools (`express`, `find`, `look`, `read`, `record`).
    Tutor,
    /// Typed Didactum desktop app control ops (`app_state`, `app_engines`, etc.).
    AppControl,
    /// Privileged kiosk + raw command escape hatch (`app_kiosk`, `didactum_command`).
    KioskAdmin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tutor => "tutor",
            Self::AppControl => "app:control",
            Self::KioskAdmin => "kiosk:admin",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tutor" => Ok(Self::Tutor),
            "app:control" | "app_control" | "control" => Ok(Self::AppControl),
            "kiosk:admin" | "kiosk_admin" => Ok(Self::KioskAdmin),
            other => Err(format!(
                "unknown scope '{other}' (expected one of: tutor, app:control, kiosk:admin)"
            )),
        }
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Set of scopes held by an MCP caller/session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeSet {
    scopes: BTreeSet<Scope>,
}

impl Default for ScopeSet {
    fn default() -> Self {
        Self::tutor_only()
    }
}

impl ScopeSet {
    /// Default tutoring session: strictly T5 (`express`, `find`, `look`, `read`, `record`).
    pub fn tutor_only() -> Self {
        let mut scopes = BTreeSet::new();
        scopes.insert(Scope::Tutor);
        Self { scopes }
    }

    /// Tutoring + typed `app:control` operations (no `didactum_command` escape hatch).
    pub fn with_app_control() -> Self {
        let mut set = Self::tutor_only();
        set.scopes.insert(Scope::AppControl);
        set
    }

    /// Full administrative scope including `kiosk:admin`.
    pub fn with_kiosk_admin() -> Self {
        let mut set = Self::with_app_control();
        set.scopes.insert(Scope::KioskAdmin);
        set
    }

    /// Parse comma- or whitespace-separated scopes. Always includes `tutor` unless empty fails.
    pub fn parse_list(raw: &str) -> Result<Self, String> {
        let mut scopes = BTreeSet::new();
        for token in raw.split([',', ' ', ';']).filter(|t| !t.trim().is_empty()) {
            let scope = Scope::parse(token)?;
            if scope == Scope::KioskAdmin {
                scopes.insert(Scope::AppControl);
            }
            scopes.insert(scope);
        }
        if scopes.is_empty() {
            scopes.insert(Scope::Tutor);
        }
        Ok(Self { scopes })
    }

    pub fn has(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    pub fn has_tutor(&self) -> bool {
        self.has(Scope::Tutor)
    }

    pub fn has_app_control(&self) -> bool {
        self.has(Scope::AppControl)
    }

    pub fn has_kiosk_admin(&self) -> bool {
        self.has(Scope::KioskAdmin)
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.scopes.iter().map(|s| s.as_str()).collect()
    }
}
