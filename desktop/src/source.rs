//! Where the window's data comes from, decided from the command line and environment.
//!
//! Launched with nothing, the app is the installed app: it opens the platform's own
//! database (`swiftcloud_core::cache::default_database_path`, Swift's `AppModel.make`) in place
//! and keeps its queue, equalizer, volume and settings there. Everything that is a test
//! or screenshot run says so with a flag and never reaches that file:
//!
//!   --db PATH / SWIFTCLOUD_DB   that database (a scratch copy unless
//!                                SWIFTCLOUD_DB_INPLACE=1)
//!   --fixture, --parity, --state, --signed-out
//!                                the JSON fixture / embedded sample (the parity
//!                                screenshots)
//!   --second-instance            the default database, but as a scratch copy (a window
//!                                next to the real app saves nothing)

use std::path::PathBuf;

/// The inputs of the decision (a struct so tests don't touch the process environment).
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub db: Option<PathBuf>,
    /// `SWIFTCLOUD_DB` is set.
    pub env_db: bool,
    /// `SWIFTCLOUD_DB_INPLACE=1`.
    pub env_in_place: bool,
    pub fixture: bool,
    pub parity: bool,
    pub state: bool,
    pub signed_out: bool,
    pub second_instance: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The fixture (or the embedded sample): no database, no services.
    Fixture,
    /// A database named by the caller (`path` None: `SWIFTCLOUD_DB`).
    Database { path: Option<PathBuf>, in_place: bool },
    /// The platform's app database; `scratch`: a throwaway copy of it.
    Default { scratch: bool },
}

pub fn resolve(f: &Flags) -> Source {
    if f.db.is_some() || f.env_db {
        return Source::Database { path: f.db.clone(), in_place: f.env_in_place };
    }
    if f.fixture || f.parity || f.state || f.signed_out {
        return Source::Fixture;
    }
    Source::Default { scratch: f.second_instance }
}

impl Source {
    /// The player may save its state (queue, equalizer, volume) into the database.
    pub fn saves(&self) -> bool {
        matches!(self, Source::Database { in_place: true, .. } | Source::Default { scratch: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_given_opens_the_app_database_in_place() {
        let s = resolve(&Flags::default());
        assert_eq!(s, Source::Default { scratch: false });
        assert!(s.saves());
    }

    #[test]
    fn test_and_screenshot_runs_never_reach_it() {
        for f in [
            Flags { fixture: true, ..Default::default() },
            Flags { parity: true, ..Default::default() },
            Flags { state: true, ..Default::default() },
            Flags { signed_out: true, ..Default::default() },
        ] {
            assert_eq!(resolve(&f), Source::Fixture, "{f:?}");
        }
        // A database named on the command line or in the environment wins over those,
        // and is a scratch copy unless asked otherwise.
        let named = Flags { db: Some("/tmp/x.sqlite".into()), parity: true, ..Default::default() };
        assert_eq!(resolve(&named), Source::Database { path: Some("/tmp/x.sqlite".into()), in_place: false });
        assert!(!resolve(&named).saves());
        let env = Flags { env_db: true, env_in_place: true, ..Default::default() };
        assert_eq!(resolve(&env), Source::Database { path: None, in_place: true });
        assert!(resolve(&env).saves());
    }

    #[test]
    fn a_second_instance_works_on_a_copy_of_the_app_database() {
        let s = resolve(&Flags { second_instance: true, ..Default::default() });
        assert_eq!(s, Source::Default { scratch: true });
        assert!(!s.saves());
    }
}
