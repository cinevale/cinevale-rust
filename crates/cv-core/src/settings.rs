//! Settings and secrets, each in one file under the home, written whole (`foundation/PLAN.md` §3.3).
//!
//! - `settings.toml` holds one section per feature (`[player]`, `[torrents]`...). Each feature reads and writes its
//!   own section as a typed struct implementing [`SettingsSection`].
//! - `secrets.toml` holds keys and passwords only, apart from settings so settings can be shown or shared; values
//!   come back as [`Secret`].
//!
//! Rules: a value that fails to parse falls back to its default and is reported as a [`Fix`], **without rewriting the
//! file** (a bad hand edit isn't erased until the user saves). Sections and keys this build doesn't know (another
//! feature's, a newer version's) are kept and written back unchanged. A file from a newer version, or one that can't
//! be read at all, is opened read-only: saving is refused until the user agrees to replace it.
//!
//! Loading and saving touch the disk: call them at start, or off the UI thread.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::Secret;
use crate::fs::{FsError, write_atomic};
use crate::home::{AppHome, RelPath};

/// The settings file format this build writes. A file with a higher `version` is opened read-only.
pub const VERSION: i64 = 1;

/// The largest settings or secrets file read; anything bigger is treated as damaged.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

const SETTINGS_FILE: &str = "settings.toml";
const SECRETS_FILE: &str = "secrets.toml";
const HEADER: &str = "# Cinevale's settings, written by the app. Comments are not kept when it saves.\n";

/// One feature's section of `settings.toml`, as a typed struct.
///
/// Every field needs a default (`#[serde(default)]` on the struct and a [`Default`] impl), so a missing or bad key
/// falls back to it.
pub trait SettingsSection: Serialize + DeserializeOwned + Default {
    /// The section's name in the file (`player`, `live-tv`...).
    const NAME: &'static str;

    /// Checks values that parsed but are out of range, fixing each in place and saying what was fixed.
    fn validate(&mut self) -> Vec<Fix> {
        Vec::new()
    }
}

/// A value that couldn't be used as written and was replaced, to show in Settings and the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    /// The section.
    pub section: String,
    /// The key, or empty when the whole section was replaced.
    pub key: String,
    /// What was done, for the user.
    pub message: String,
}

impl Fix {
    /// A key that couldn't be used and now has its default.
    #[must_use]
    pub fn default_used(section: &str, key: &str) -> Self {
        Self {
            section: section.to_owned(),
            key: key.to_owned(),
            message: format!("{section}.{key} wasn't a valid value, so the default is used."),
        }
    }
}

impl fmt::Display for Fix {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Why a file is open read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOnly {
    /// It was written by a newer version of the app.
    Newer {
        /// The version in the file.
        version: i64,
    },
    /// It couldn't be read (not TOML, too big, not text, unreadable).
    Damaged {
        /// Why, for the user.
        reason: String,
    },
}

impl fmt::Display for ReadOnly {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Newer { version } => write!(
                f,
                "These settings were saved by a newer version of Cinevale (format {version}). They're used as far as \
                 they can be, but not saved, so the newer version keeps them."
            ),
            Self::Damaged { reason } => write!(
                f,
                "The settings file couldn't be read ({reason}), so defaults are used. It's left as it is until you \
                 save."
            ),
        }
    }
}

/// Why settings or secrets couldn't be changed or saved.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// The file is open read-only; [`Settings::allow_overwrite`] lifts it once the user agrees.
    #[error("{0}")]
    ReadOnly(ReadOnly),
    /// A secret's name isn't a valid key.
    #[error("{0:?} isn't a valid secret name")]
    InvalidKey(String),
    /// A section couldn't be turned into TOML (a bug in its type).
    #[error("the {section} settings couldn't be written: {reason}")]
    Serialize {
        /// The section.
        section: String,
        /// Why.
        reason: String,
    },
    /// Writing the file failed.
    #[error("the settings couldn't be saved: {0}")]
    Write(#[from] FsError),
}

/// Reads a file whole if it's there, at most [`MAX_FILE_BYTES`]. `Ok(None)`: no file yet.
fn read_capped(path: &Path) -> Result<Option<String>, String> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("it's too big".to_owned());
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| "it isn't text".to_owned())
}

/// Parses a file's text into its table, checking its version.
fn parse_file(text: Option<String>) -> (toml::Table, Option<ReadOnly>) {
    let Some(text) = text else {
        return (toml::Table::new(), None);
    };
    let table = match text.parse::<toml::Table>() {
        Ok(t) => t,
        Err(e) => {
            let reason = format!("it isn't valid TOML: {}", e.message());
            return (toml::Table::new(), Some(ReadOnly::Damaged { reason }));
        }
    };
    let read_only = match table.get("version") {
        None => None,
        Some(toml::Value::Integer(v)) if *v <= VERSION => None,
        Some(toml::Value::Integer(v)) => Some(ReadOnly::Newer { version: *v }),
        Some(_) => Some(ReadOnly::Damaged {
            reason: "its version isn't a number".to_owned(),
        }),
    };
    (table, read_only)
}

fn load_table(path: &Path) -> (toml::Table, Option<ReadOnly>) {
    match read_capped(path) {
        Ok(text) => parse_file(text),
        Err(reason) => (toml::Table::new(), Some(ReadOnly::Damaged { reason })),
    }
}

fn write_table(path: &Path, table: &toml::Table) -> Result<(), SettingsError> {
    let mut out = table.clone();
    out.insert("version".to_owned(), toml::Value::Integer(VERSION));
    let body = toml::to_string(&out).map_err(|e| SettingsError::Serialize {
        section: String::new(),
        reason: e.to_string(),
    })?;
    write_atomic(path, format!("{HEADER}{body}").as_bytes())?;
    Ok(())
}

fn home_file(home: &AppHome, name: &str) -> PathBuf {
    // The names are constants checked by the tests below, so this can't fail at run time.
    RelPath::new(name).map_or_else(|_| home.root().join(name), |rel| home.path(&rel))
}

/// `settings.toml`: every feature's section, plus whatever this build doesn't know, kept as it was.
#[derive(Debug)]
pub struct Settings {
    path: PathBuf,
    table: toml::Table,
    read_only: Option<ReadOnly>,
}

impl Settings {
    /// Loads `settings.toml` from the home. Never fails: a missing file gives defaults; a file that can't be used
    /// gives defaults and opens read-only (see [`Settings::read_only`]).
    #[must_use]
    pub fn load(home: &AppHome) -> Self {
        Self::load_from(home_file(home, SETTINGS_FILE))
    }

    /// Loads the settings file at `path` (tests and tools).
    #[must_use]
    pub fn load_from(path: PathBuf) -> Self {
        let (table, read_only) = load_table(&path);
        Self { path, table, read_only }
    }

    /// Why the file is read-only, if it is: show it in Settings.
    #[must_use]
    pub fn read_only(&self) -> Option<&ReadOnly> {
        self.read_only.as_ref()
    }

    /// The user agreed to replace a damaged or newer file: saving is allowed again.
    pub fn allow_overwrite(&mut self) {
        self.read_only = None;
    }

    /// Reads section `S`. A key whose value doesn't fit its type keeps its default and is reported; then
    /// [`SettingsSection::validate`] checks ranges. The file isn't changed.
    #[must_use]
    pub fn section<S: SettingsSection>(&self) -> (S, Vec<Fix>) {
        let mut fixes = Vec::new();
        let raw = match self.table.get(S::NAME) {
            None => toml::Table::new(),
            Some(toml::Value::Table(t)) => t.clone(),
            Some(_) => {
                fixes.push(Fix {
                    section: S::NAME.to_owned(),
                    key: String::new(),
                    message: format!("The {} settings weren't a section, so defaults are used.", S::NAME),
                });
                toml::Table::new()
            }
        };
        // Add the file's keys one at a time onto the defaults, keeping each that still parses: one bad key costs
        // only that key.
        let mut kept = toml::Table::new();
        for (key, value) in raw {
            let mut trial = kept.clone();
            trial.insert(key.clone(), value);
            if trial.clone().try_into::<S>().is_ok() {
                kept = trial;
            } else {
                fixes.push(Fix::default_used(S::NAME, &key));
            }
        }
        let mut section: S = kept.try_into().unwrap_or_default();
        fixes.extend(section.validate());
        (section, fixes)
    }

    /// Puts `value` in memory as section `S`; [`Settings::save`] writes it. Keys of the section this build doesn't
    /// know are kept.
    ///
    /// # Errors
    /// [`SettingsError::Serialize`] when the section can't be written as TOML (a bug in its type).
    pub fn set<S: SettingsSection>(&mut self, value: &S) -> Result<(), SettingsError> {
        let new = toml::Table::try_from(value).map_err(|e| SettingsError::Serialize {
            section: S::NAME.to_owned(),
            reason: e.to_string(),
        })?;
        let section = match self.table.remove(S::NAME) {
            Some(toml::Value::Table(mut old)) => {
                old.extend(new);
                old
            }
            _ => new,
        };
        self.table.insert(S::NAME.to_owned(), toml::Value::Table(section));
        Ok(())
    }

    /// Writes the whole file (atomically, owner-only).
    ///
    /// # Errors
    /// [`SettingsError::ReadOnly`] when the file is read-only; otherwise what writing failed with.
    pub fn save(&self) -> Result<(), SettingsError> {
        if let Some(why) = &self.read_only {
            return Err(SettingsError::ReadOnly(why.clone()));
        }
        write_table(&self.path, &self.table)
    }

    /// [`Settings::set`] then [`Settings::save`]: for a change saved at once (a pill the user picked).
    ///
    /// # Errors
    /// As [`Settings::set`] and [`Settings::save`]; on failure the change stays in memory.
    pub fn save_section<S: SettingsSection>(&mut self, value: &S) -> Result<(), SettingsError> {
        self.set(value)?;
        self.save()
    }
}

/// `secrets.toml`: API keys and passwords by name (`tmdb.key`, `torrents.qbittorrent.password`...). Values are
/// [`Secret`]s: never logged or shown.
#[derive(Debug)]
pub struct Secrets {
    path: PathBuf,
    values: BTreeMap<String, Secret>,
    other: toml::Table,
    read_only: Option<ReadOnly>,
}

/// Checks a secret's name: a lowercase letter or digit, then up to 63 lowercase letters, digits, `.`, `_` or `-`.
fn valid_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
        && key.len() <= 64
}

impl Secrets {
    /// Loads `secrets.toml` from the home, with the same rules as [`Settings::load`].
    #[must_use]
    pub fn load(home: &AppHome) -> Self {
        Self::load_from(home_file(home, SECRETS_FILE))
    }

    /// Loads the secrets file at `path` (tests and tools).
    #[must_use]
    pub fn load_from(path: PathBuf) -> Self {
        let (mut table, mut read_only) = load_table(&path);
        let mut values = BTreeMap::new();
        match table.remove("secrets") {
            None => {}
            Some(toml::Value::Table(entries)) => {
                for (key, value) in entries {
                    match value {
                        toml::Value::String(s) if valid_key(&key) => {
                            values.insert(key, Secret::new(s));
                        }
                        // A bad entry would be lost on the next save: keep the file as it is until the user agrees.
                        _ => {
                            read_only.get_or_insert(ReadOnly::Damaged {
                                reason: "an entry in it isn't a valid secret".to_owned(),
                            });
                        }
                    }
                }
            }
            Some(_) => {
                read_only.get_or_insert(ReadOnly::Damaged {
                    reason: "its secrets aren't a section".to_owned(),
                });
            }
        }
        Self {
            path,
            values,
            other: table,
            read_only,
        }
    }

    /// The secret named `key`, if one is saved.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Secret> {
        self.values.get(key)
    }

    /// Keeps `value` under `key` in memory; [`Secrets::save`] writes it. An empty value removes the key.
    ///
    /// # Errors
    /// [`SettingsError::InvalidKey`] when the name isn't valid.
    pub fn set(&mut self, key: &str, value: Secret) -> Result<(), SettingsError> {
        if !valid_key(key) {
            return Err(SettingsError::InvalidKey(key.to_owned()));
        }
        if value.is_empty() {
            self.values.remove(key);
        } else {
            self.values.insert(key.to_owned(), value);
        }
        Ok(())
    }

    /// Why the file is read-only, if it is.
    #[must_use]
    pub fn read_only(&self) -> Option<&ReadOnly> {
        self.read_only.as_ref()
    }

    /// The user agreed to replace a damaged or newer file.
    pub fn allow_overwrite(&mut self) {
        self.read_only = None;
    }

    /// Writes the whole file (atomically, owner-only).
    ///
    /// # Errors
    /// [`SettingsError::ReadOnly`] when the file is read-only; otherwise what writing failed with.
    pub fn save(&self) -> Result<(), SettingsError> {
        if let Some(why) = &self.read_only {
            return Err(SettingsError::ReadOnly(why.clone()));
        }
        let mut table = self.other.clone();
        let entries: toml::Table = self
            .values
            .iter()
            .map(|(k, v)| (k.clone(), toml::Value::String(v.expose().to_owned())))
            .collect();
        table.insert("secrets".to_owned(), toml::Value::Table(entries));
        write_table(&self.path, &table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde::Deserialize;

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Player {
        cushion: bool,
        pause_screen_delay_s: u32,
        name: String,
    }

    impl Default for Player {
        fn default() -> Self {
            Self {
                cushion: false,
                pause_screen_delay_s: 7,
                name: "Cinevale".to_owned(),
            }
        }
    }

    impl SettingsSection for Player {
        const NAME: &'static str = "player";
        fn validate(&mut self) -> Vec<Fix> {
            if [5, 7, 10, 20].contains(&self.pause_screen_delay_s) {
                Vec::new()
            } else {
                self.pause_screen_delay_s = 7;
                vec![Fix::default_used(Self::NAME, "pause_screen_delay_s")]
            }
        }
    }

    fn scratch() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        (dir, path)
    }

    #[test]
    fn the_file_names_are_valid_rel_paths() {
        assert!(RelPath::new(SETTINGS_FILE).is_ok());
        assert!(RelPath::new(SECRETS_FILE).is_ok());
    }

    #[test]
    fn no_file_gives_defaults_and_saving_creates_it() {
        let (_dir, path) = scratch();
        let mut settings = Settings::load_from(path.clone());
        assert_eq!(settings.section::<Player>(), (Player::default(), vec![]));
        let changed = Player {
            cushion: true,
            ..Player::default()
        };
        settings.save_section(&changed).unwrap();
        let again = Settings::load_from(path.clone());
        assert_eq!(again.section::<Player>().0, changed);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("version = 1"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn a_bad_value_falls_back_alone_and_the_file_is_untouched() {
        let (_dir, path) = scratch();
        let text = "[player]\ncushion = \"yes please\"\npause_screen_delay_s = 10\nname = \"Mine\"\n";
        std::fs::write(&path, text).unwrap();
        let settings = Settings::load_from(path.clone());
        let (player, fixes) = settings.section::<Player>();
        assert_eq!(
            player,
            Player {
                cushion: false,
                pause_screen_delay_s: 10,
                name: "Mine".to_owned()
            }
        );
        assert_eq!(fixes, vec![Fix::default_used("player", "cushion")]);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "loading must not rewrite the file"
        );
    }

    #[test]
    fn out_of_range_values_are_fixed_by_validate() {
        let (_dir, path) = scratch();
        std::fs::write(&path, "[player]\npause_screen_delay_s = 3\n").unwrap();
        let (player, fixes) = Settings::load_from(path).section::<Player>();
        assert_eq!(player.pause_screen_delay_s, 7);
        assert_eq!(fixes.len(), 1);
    }

    #[test]
    fn unknown_sections_and_keys_survive_a_save() {
        let (_dir, path) = scratch();
        std::fs::write(
            &path,
            "[player]\ncushion = true\nfuture_key = 3\n\n[torrents]\nlimit = 50\n",
        )
        .unwrap();
        let mut settings = Settings::load_from(path.clone());
        let (mut player, _) = settings.section::<Player>();
        player.name = "Changed".to_owned();
        settings.save_section(&player).unwrap();
        let table: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        assert_eq!(table["torrents"]["limit"].as_integer(), Some(50));
        assert_eq!(table["player"]["future_key"].as_integer(), Some(3));
        assert_eq!(table["player"]["name"].as_str(), Some("Changed"));
    }

    #[test]
    fn a_newer_file_is_used_but_never_saved_over() {
        let (_dir, path) = scratch();
        let text = "version = 2\n[player]\ncushion = true\n";
        std::fs::write(&path, text).unwrap();
        let mut settings = Settings::load_from(path.clone());
        assert_eq!(settings.read_only(), Some(&ReadOnly::Newer { version: 2 }));
        assert!(settings.section::<Player>().0.cushion);
        assert!(matches!(settings.save(), Err(SettingsError::ReadOnly(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        settings.allow_overwrite();
        settings.save().unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("version = 1"));
    }

    #[test]
    fn a_damaged_file_gives_defaults_and_is_kept_until_the_user_agrees() {
        for text in ["[player\ncushion = tru", "version = \"x\"\n"] {
            let (_dir, path) = scratch();
            std::fs::write(&path, text).unwrap();
            let settings = Settings::load_from(path.clone());
            assert!(
                matches!(settings.read_only(), Some(ReadOnly::Damaged { .. })),
                "{text:?}"
            );
            assert!(matches!(settings.save(), Err(SettingsError::ReadOnly(_))));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_huge_or_binary_file_is_treated_as_damaged() {
        let (_dir, path) = scratch();
        std::fs::write(&path, vec![b'#'; usize::try_from(MAX_FILE_BYTES).unwrap() + 1]).unwrap();
        assert!(matches!(
            Settings::load_from(path.clone()).read_only(),
            Some(ReadOnly::Damaged { .. })
        ));
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(matches!(
            Settings::load_from(path).read_only(),
            Some(ReadOnly::Damaged { .. })
        ));
    }

    #[test]
    fn a_section_that_isnt_a_table_falls_back_whole() {
        let (_dir, path) = scratch();
        std::fs::write(&path, "player = 5\n").unwrap();
        let (player, fixes) = Settings::load_from(path).section::<Player>();
        assert_eq!(player, Player::default());
        assert_eq!(fixes.len(), 1);
    }

    #[test]
    fn secrets_round_trip_apart_from_settings_and_never_print() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.toml");
        let mut secrets = Secrets::load_from(path.clone());
        secrets.set("tmdb.key", Secret::new("abcdef0123456789")).unwrap();
        secrets.save().unwrap();
        let again = Secrets::load_from(path.clone());
        assert_eq!(again.get("tmdb.key").map(Secret::expose), Some("abcdef0123456789"));
        assert!(!format!("{again:?}").contains("abcdef"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let mut again = again;
        again.set("tmdb.key", Secret::new("")).unwrap();
        again.save().unwrap();
        assert!(Secrets::load_from(path).get("tmdb.key").is_none());
    }

    #[test]
    fn secret_names_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let mut secrets = Secrets::load_from(dir.path().join("s.toml"));
        for bad in ["", "Tmdb", ".x", "a b", "a/b", &"a".repeat(65)] {
            assert!(
                matches!(secrets.set(bad, Secret::new("v")), Err(SettingsError::InvalidKey(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_secrets_file_with_a_bad_entry_is_kept_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.toml");
        let text = "[secrets]\n\"tmdb.key\" = \"k\"\n\"Bad Name\" = \"v\"\nnumber = 5\n";
        std::fs::write(&path, text).unwrap();
        let secrets = Secrets::load_from(path.clone());
        assert_eq!(secrets.get("tmdb.key").map(Secret::expose), Some("k"));
        assert!(matches!(secrets.save(), Err(SettingsError::ReadOnly(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    proptest! {
        // Any text value survives a save and a load exactly (quotes, newlines, unicode, TOML syntax).
        #[test]
        fn any_string_round_trips(name in "(?s).{0,200}") {
            let (_dir, path) = scratch();
            let mut settings = Settings::load_from(path.clone());
            let player = Player { name: name.clone(), ..Player::default() };
            settings.save_section(&player).unwrap();
            prop_assert_eq!(Settings::load_from(path).section::<Player>().0.name, name);
        }

        // Whatever is in the file, loading never panics and always yields a usable section.
        #[test]
        fn loading_any_text_never_panics(text in "(?s).{0,300}") {
            let (_dir, path) = scratch();
            std::fs::write(&path, &text).unwrap();
            let settings = Settings::load_from(path);
            let (player, _) = settings.section::<Player>();
            prop_assert!([5, 7, 10, 20].contains(&player.pause_screen_delay_s));
        }
    }
}
