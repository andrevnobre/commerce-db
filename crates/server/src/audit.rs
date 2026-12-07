//! The inspection audit: who looked at what, and what they were answered
//! (`docs/design.md` §14, *The inspection audit*).
//!
//! Every Inspection call leaves one entry, written once the call is
//! decided: refused calls too, and calls with no credential or an unknown
//! one, since those are what someone reading the audit most needs to see.
//! An entry names the credential — its name, the service it was made for,
//! and its id, since names are shared when a token is rotated — and never
//! holds the token.
//!
//! The server's own sink writes one line per entry to standard error, for
//! the platform to collect and keep where the node cannot change it. Every
//! value a caller chose is quoted and escaped, so a tenant name with a
//! line break in it cannot forge a second entry.

use std::fmt;

use tonic::Code;

use crate::auth::Caller;

/// One Inspection call, decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    /// The method, such as `get_record`.
    pub call: &'static str,
    /// The credential's id and name, if the call had a known one.
    pub caller: Option<(u64, String)>,
    /// The tenant the call named; empty if it named none.
    pub tenant: String,
    /// What it asked for, such as `kind=Product id="wine-42"`.
    pub what: String,
    /// `Ok`, or the code it was refused or failed with.
    pub outcome: Code,
}

impl AuditEntry {
    pub(crate) fn new(
        call: &'static str,
        caller: Option<&Caller>,
        tenant: String,
        what: String,
        outcome: Code,
    ) -> AuditEntry {
        AuditEntry {
            call,
            caller: caller.map(|caller| {
                let credential = caller.credential();
                (credential.id, credential.name.clone())
            }),
            tenant,
            what,
            outcome,
        }
    }
}

/// The line on standard error: `audit inspect call=get_record
/// caller="support-console" credential=3 tenant="anas-wine"
/// what="kind=Product id=\"wine-42\"" outcome=ok`.
impl fmt::Display for AuditEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "audit inspect call={}", self.call)?;
        match &self.caller {
            Some((id, name)) => write!(f, " caller={name:?} credential={id}")?,
            None => write!(f, " caller=none")?,
        }
        write!(
            f,
            " tenant={:?} what={:?} outcome={}",
            self.tenant,
            self.what,
            outcome(self.outcome)
        )
    }
}

/// Where audit entries go.
pub trait Audit: Send + Sync {
    /// Records `entry`. Called on the blocking pool, once per call.
    fn record(&self, entry: &AuditEntry);
}

/// Writes each entry as one line on standard error.
#[derive(Debug, Default, Clone, Copy)]
pub struct Stderr;

impl Audit for Stderr {
    fn record(&self, entry: &AuditEntry) {
        eprintln!("commerce-db: {entry}");
    }
}

/// A status code as gRPC's documentation spells it, in lower case:
/// `ok`, `permission_denied`, `unauthenticated`.
fn outcome(code: Code) -> String {
    let name = format!("{code:?}");
    let mut snake = String::with_capacity(name.len() + 4);
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            snake.push('_');
        }
        snake.push(c.to_ascii_lowercase());
    }
    snake
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_names_the_caller_and_escapes_what_the_caller_chose() {
        let entry = AuditEntry {
            call: "get_record",
            caller: Some((3, "support-console".into())),
            tenant: "anas-wine\ncommerce-db: audit inspect forged".into(),
            what: r#"kind=Product id="wine-42""#.into(),
            outcome: Code::Ok,
        };
        let line = entry.to_string();
        assert_eq!(
            line,
            r#"audit inspect call=get_record caller="support-console" credential=3 tenant="anas-wine\ncommerce-db: audit inspect forged" what="kind=Product id=\"wine-42\"" outcome=ok"#
        );
        assert!(!line.contains('\n'));
    }

    #[test]
    fn a_refusal_without_a_credential_says_so() {
        let entry = AuditEntry {
            call: "list_tenants",
            caller: None,
            tenant: String::new(),
            what: String::new(),
            outcome: Code::Unauthenticated,
        };
        assert_eq!(
            entry.to_string(),
            r#"audit inspect call=list_tenants caller=none tenant="" what="" outcome=unauthenticated"#
        );
        assert_eq!(outcome(Code::PermissionDenied), "permission_denied");
        assert_eq!(outcome(Code::NotFound), "not_found");
    }
}
