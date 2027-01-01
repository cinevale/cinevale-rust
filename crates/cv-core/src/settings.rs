//! Settings and secrets, each in one file under the home, written whole (`foundation/PLAN.md` §3.3).
//!
//! - `settings.toml` holds one section per feature (`[player]`, `[torrents]`...). Each feature reads and writes its
//!   own section as a typed struct implementing [`SettingsSection`].
//! - `secrets.toml` holds keys and passwords only, apart from settings so settings can be shown or shared; values
//!   come back as [`Secret`].
//!
//! Saving keeps the file's comments and layout: only the values that changed are rewritten, each in its place.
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
const HEADER: &str = "# Cinevale's settings. You can edit this file while Cinevale isn't running; comments are kept.\n";

/// One feature's section of `settings.toml`, as a typed struct.
///
/// Every field needs a default (`#[serde(default)]` on the struct and a [`Default`] impl), so a missing or bad key
/// falls back to it.
pub trait SettingsSection: Serialize + DeserializeOwned + Default {
    /// The section's name in the file (`player`, `live-tv`...).
    const NAME: &'static str;

    /// Keys that may be absent (an `Option` left out when `None`): saving without one removes it from the file,
    /// where a key the section doesn't know (a newer version's) stays.
    const OPTIONAL_KEYS: &'static [&'static str] = &[];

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
///
/// Only a regular file is read: something else at the path (a FIFO, a device, a folder) would block or never end, so
/// it's refused. The file is opened without blocking and checked through the open handle, so it can't be swapped in
/// between a check and the open.
fn read_capped(path: &Path) -> Result<Option<String>, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // A regular file ignores O_NONBLOCK; a FIFO with no writer would otherwise block the open forever.
        options.custom_flags(i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or(0));
    }
    let file = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if !file.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("it isn't a regular file".to_owned());
    }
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

/// What a file held: its values, its text as an editable document (to save back with its comments), and why it's
/// read-only, if it is.
struct Loaded {
    table: toml::Table,
    doc: toml_edit::DocumentMut,
    read_only: Option<ReadOnly>,
}

/// Parses a file's text into its table and document, checking its version.
fn parse_file(text: Option<String>) -> Loaded {
    let empty = |read_only| Loaded {
        table: toml::Table::new(),
        doc: toml_edit::DocumentMut::new(),
        read_only,
    };
    let Some(text) = text else {
        return empty(None);
    };
    let table = match text.parse::<toml::Table>() {
        Ok(t) => t,
        Err(e) => {
            let reason = format!("it isn't valid TOML: {}", e.message());
            return empty(Some(ReadOnly::Damaged { reason }));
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
    // The same text as an editable document. Both parsers follow TOML 1.1; should they ever disagree, saving falls
    // back to writing the values without the old layout.
    let doc = text.parse::<toml_edit::DocumentMut>().unwrap_or_default();
    Loaded { table, doc, read_only }
}

fn load_table(path: &Path) -> Loaded {
    match read_capped(path) {
        Ok(text) => parse_file(text),
        Err(reason) => Loaded {
            table: toml::Table::new(),
            doc: toml_edit::DocumentMut::new(),
            read_only: Some(ReadOnly::Damaged { reason }),
        },
    }
}

/// `value` as an editable TOML value.
fn edit_value(value: &toml::Value) -> Result<toml_edit::Value, String> {
    value.to_string().parse::<toml_edit::Value>().map_err(|e| e.to_string())
}

/// Whether the document's `old` value means `value`.
fn same_value(old: &toml_edit::Value, value: &toml::Value) -> bool {
    format!("v = {}", old.clone().decorated("", ""))
        .parse::<toml::Table>()
        .is_ok_and(|t| t.get("v") == Some(value))
}

/// Makes `doc` hold exactly `table`'s values, touching only what differs: an unchanged value keeps its text and
/// comments; a changed one is replaced in its place, keeping the comments around it; keys `table` doesn't have are
/// removed; new ones are added (sections as `[section]`).
fn merge(doc: &mut toml_edit::Table, table: &toml::Table) -> Result<(), String> {
    doc.retain(|key, _| table.contains_key(key));
    for (key, value) in table {
        match (doc.get_mut(key), value) {
            (Some(toml_edit::Item::Table(section)), toml::Value::Table(values)) => merge(section, values)?,
            (None, toml::Value::Table(values)) => {
                let mut section = toml_edit::Table::new();
                merge(&mut section, values)?;
                doc.insert(key, toml_edit::Item::Table(section));
            }
            // Unchanged (by value, not by spelling: 'x' and "x" are the same): left exactly as written.
            (Some(toml_edit::Item::Value(old)), _) if same_value(old, value) => {}
            (Some(toml_edit::Item::Value(old)), _) => {
                let mut new = edit_value(value)?;
                *new.decor_mut() = old.decor().clone();
                *old = new;
            }
            _ => {
                doc.insert(key, toml_edit::Item::Value(edit_value(value)?));
            }
        }
    }
    Ok(())
}

fn write_table(path: &Path, doc: &toml_edit::DocumentMut, table: &toml::Table) -> Result<(), SettingsError> {
    let mut out = table.clone();
    out.insert("version".to_owned(), toml::Value::Integer(VERSION));
    let mut doc = doc.clone();
    let fresh = doc.is_empty();
    merge(doc.as_table_mut(), &out).map_err(|reason| SettingsError::Serialize {
        section: String::new(),
        reason,
    })?;
    if fresh {
        doc.decor_mut().set_prefix(HEADER);
    }
    write_atomic(path, doc.to_string().as_bytes())?;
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
    /// The file as loaded, to save back with its comments.
    doc: toml_edit::DocumentMut,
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
        let Loaded { table, doc, read_only } = load_table(&path);
        Self {
            path,
            table,
            doc,
            read_only,
        }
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
                old.retain(|key, _| !S::OPTIONAL_KEYS.contains(&key));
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
        write_table(&self.path, &self.doc, &self.table)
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
pub struct Secrets {
    path: PathBuf,
    values: BTreeMap<String, Secret>,
    other: toml::Table,
    /// The file as loaded, to save back with its comments.
    doc: toml_edit::DocumentMut,
    read_only: Option<ReadOnly>,
}

// Not derived: the loaded document holds the file's text, secrets included, and must never be printed.
impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("path", &self.path)
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .field("read_only", &self.read_only)
            .finish_non_exhaustive()
    }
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
        let Loaded {
            mut table,
            doc,
            mut read_only,
        } = load_table(&path);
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
            doc,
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
        write_table(&self.path, &self.doc, &table)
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
    fn saving_keeps_comments_layout_and_unknown_sections() {
        let (_dir, path) = scratch();
        let original = "# my notes about Cinevale\nversion = 1\n\n# how the player behaves\n[player]\ncushion = false # off for now\npause_screen_delay_s = 10   # aligned by hand\nname = 'Cinevale' # literal string\n\n[other-feature] # a feature this build doesn't have\nanswer = 42\n";
        std::fs::write(&path, original).unwrap();
        let mut settings = Settings::load_from(path.clone());
        let (mut player, fixes) = settings.section::<Player>();
        assert!(fixes.is_empty(), "{fixes:?}");
        player.cushion = true;
        settings.save_section(&player).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        // Only the changed value differs; its comment, every other line and the unknown section stay as written.
        assert_eq!(
            saved,
            original.replace("cushion = false # off for now", "cushion = true # off for now")
        );
        assert!(Settings::load_from(path).section::<Player>().0.cushion);
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    #[serde(default)]
    struct WithOption {
        device: Option<String>,
    }

    impl SettingsSection for WithOption {
        const NAME: &'static str = "audio";
        const OPTIONAL_KEYS: &'static [&'static str] = &["device"];
    }

    #[test]
    fn an_option_set_back_to_none_leaves_the_file_and_unknown_keys_stay() {
        let (_dir, path) = scratch();
        std::fs::write(
            &path,
            "version = 1
[audio]
from_a_newer_version = true
",
        )
        .unwrap();
        let mut settings = Settings::load_from(path.clone());
        settings
            .save_section(&WithOption {
                device: Some("speakers".to_owned()),
            })
            .unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("device = \"speakers\"")
        );
        settings.save_section(&WithOption { device: None }).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("device"), "{saved}");
        assert!(saved.contains("from_a_newer_version = true"), "{saved}");
        assert_eq!(Settings::load_from(path).section::<WithOption>().0.device, None);
    }

    #[test]
    fn secrets_keep_comments_and_removed_keys_go() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.toml");
        std::fs::write(
            &path,
            "# keys\n[secrets]\n# TMDB, from my account page\n\"tmdb.key\" = \"old\"\n\"torrents.password\" = \"pw\"\n",
        )
        .unwrap();
        let mut secrets = Secrets::load_from(path.clone());
        secrets.set("tmdb.key", Secret::new("new")).unwrap();
        secrets.set("torrents.password", Secret::new("")).unwrap();
        secrets.save().unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            saved.contains("# TMDB, from my account page\n\"tmdb.key\" = \"new\""),
            "{saved}"
        );
        // `version` is added (above the first section: TOML puts top-level keys first); the comment stays.
        assert!(saved.contains("# keys\n[secrets]"), "{saved}");
        assert!(!saved.contains("torrents.password"), "{saved}");
    }

    /// Loads `path` on another thread, failing (not hanging) if that takes longer than a few seconds.
    fn load_bounded(path: PathBuf) -> Settings {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(Settings::load_from(path));
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("loading blocked on something that isn't a regular file")
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_at_the_path_is_refused_without_blocking() {
        let (_dir, path) = scratch();
        let made = std::process::Command::new("mkfifo").arg(&path).status().unwrap();
        assert!(made.success());
        let mut settings = load_bounded(path.clone());
        assert!(matches!(settings.read_only(), Some(ReadOnly::Damaged { reason }) if reason.contains("regular")));
        // Read-only, so it's never written over by mistake.
        assert!(matches!(
            settings.save_section(&Player::default()),
            Err(SettingsError::ReadOnly(_))
        ));
    }

    #[test]
    fn a_folder_at_the_path_is_refused() {
        let (_dir, path) = scratch();
        std::fs::create_dir(&path).unwrap();
        let settings = load_bounded(path);
        assert!(matches!(settings.read_only(), Some(ReadOnly::Damaged { .. })));
    }

    fn toml_value() -> impl Strategy<Value = toml::Value> {
        let leaf = prop_oneof![
            any::<i64>().prop_map(toml::Value::Integer),
            any::<bool>().prop_map(toml::Value::Boolean),
            ".{0,24}".prop_map(toml::Value::String),
            (-1e9f64..1e9).prop_map(toml::Value::Float),
        ];
        leaf.prop_recursive(2, 12, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(toml::Value::Array),
                prop::collection::btree_map("[a-z_-]{1,8}", inner, 0..4)
                    .prop_map(|m| toml::Value::Table(m.into_iter().collect())),
            ]
        })
    }

    proptest! {
        // Whatever the values (odd strings, nested arrays and tables), saving over a file with comments writes
        // exactly those values back.
        #[test]
        fn saved_values_read_back_exactly(
            section in prop::collection::btree_map("[a-z_]{1,8}", toml_value(), 0..6),
        ) {
            let (_dir, path) = scratch();
            std::fs::write(&path, "# a comment\n[x]\nold = 1 # gone\nkept = 'yes'\n").unwrap();
            let mut settings = Settings::load_from(path.clone());
            let section: toml::Table = section.into_iter().collect();
            settings.table.insert("x".to_owned(), toml::Value::Table(section.clone()));
            settings.save().unwrap();
            let again = Settings::load_from(path);
            prop_assert!(again.read_only().is_none());
            prop_assert_eq!(again.table.get("x"), Some(&toml::Value::Table(section)));
        }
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
