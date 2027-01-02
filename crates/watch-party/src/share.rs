//! Sharing titles and following the host's media (watch-party PLAN.md section 3.11), the parts without a window:
//! converting between the app's and the protocol's title types, checking an offer before it's sent, deciding what
//! of the host's to open (at most once per 2 s), and the `party_share` rows that resume at start.

use std::time::Duration;

use cv_app_api::media::{ShareOffer, TitleFile};
use cv_app_api::{Db, Migration};
use cv_core::ids::{Fingerprint, InfoHash, MediaKind, SeasonEpisode, TmdbId};
use cv_room_protocol::codec::{from_bytes, to_bytes};
use cv_room_protocol::media::{MediaSource, Share, TitleLink};

/// How soon the same host source is tried again after "not yet" or a failure (`SyncController.cpp:460-473`).
pub const FOLLOW_EVERY: Duration = Duration::from_secs(2);
/// Offers kept per room, by fingerprint (`SyncController.cpp:75-81`).
pub const OFFERS_KEPT: usize = 500;

/// The table of offers taken in a room, waiting for their download to finish (PLAN.md section 3.12).
pub const MIGRATIONS: &[Migration] = &[Migration {
    id: "watch-party/0001-party-share",
    sql: "CREATE TABLE party_share (
        info_hash BLOB PRIMARY KEY CHECK(length(info_hash) = 20),
        size INTEGER NOT NULL,
        fingerprint BLOB NOT NULL CHECK(length(fingerprint) = 32),
        kind TEXT NOT NULL,
        tmdb_id INTEGER NOT NULL,
        season INTEGER,
        episode INTEGER,
        name TEXT NOT NULL,
        title TEXT NOT NULL,
        year INTEGER,
        accepted_at INTEGER NOT NULL
    ) STRICT;",
}];

/// The protocol's form of a title's file.
#[must_use]
pub fn to_link(t: &TitleFile) -> TitleLink {
    TitleLink {
        kind: t.kind,
        tmdb: t.tmdb,
        episode: t.episode,
        fingerprint: t.fingerprint,
    }
}

/// The app's form of a title's file.
#[must_use]
pub fn to_title(l: &TitleLink) -> TitleFile {
    TitleFile {
        kind: l.kind,
        tmdb: l.tmdb,
        episode: l.episode,
        fingerprint: l.fingerprint,
    }
}

/// `offer` as the room sends it, checked as a peer would check it (size, year, a visible name, the episode's
/// presence matching the kind); `None` when it wouldn't pass.
#[must_use]
pub fn offer_to_share(offer: &ShareOffer) -> Option<Share> {
    let share = Share {
        title: to_link(&offer.title),
        info_hash: offer.info_hash,
        size: offer.size,
        name: offer.name.clone(),
        title_text: offer.title_text.clone(),
        year: offer.year,
    };
    // What a peer decodes is what's checked: one rule on both sides.
    let back: Share = from_bytes(&to_bytes(&share)).ok()?;
    (back == share).then_some(back)
}

/// What a share card calls the title: its name, with the episode for a series' file (`RoomPanel.qml:452-453`).
#[must_use]
pub fn card_label(s: &Share) -> String {
    let name = if s.title_text.is_empty() {
        s.name.clone()
    } else {
        s.title_text.clone()
    };
    match s.title.episode {
        Some(e) => format!("{name} S{} E{}", e.season(), e.episode()),
        None => name,
    }
}

/// Keeps `share` among `offers`: the newest per fingerprint and size, at most [`OFFERS_KEPT`] (oldest go).
pub fn keep_offer(offers: &mut Vec<Share>, share: Share) {
    offers.retain(|o| !(o.title.fingerprint == share.title.fingerprint && o.size == share.size));
    offers.push(share);
    if offers.len() > OFFERS_KEPT {
        let extra = offers.len() - OFFERS_KEPT;
        offers.drain(..extra);
    }
}

/// The offer seen in this room for exactly this title, size and fingerprint: where a followed title's download
/// comes from. The torrent's ID always comes from the offer, never the host's state.
#[must_use]
pub fn offer_for<'a>(offers: &'a [Share], title: &TitleLink, size: u64) -> Option<&'a Share> {
    offers.iter().rev().find(|o| o.title == *title && o.size == size)
}

/// Decides when to open the host's source: when it differs from ours, at most once per [`FOLLOW_EVERY`] for the same
/// source ("not yet" tries again at the host's next state after that).
#[derive(Debug, Default)]
pub struct Follower {
    last: Option<(MediaSource, i64)>,
}

impl Follower {
    /// What to open now, if anything: `host` is the host's source, `ours` what our player has open.
    pub fn step(&mut self, host: Option<&MediaSource>, ours: Option<&MediaSource>, now_ms: i64) -> Option<MediaSource> {
        let host = host?;
        if Some(host) == ours {
            return None;
        }
        let every = i64::try_from(FOLLOW_EVERY.as_millis()).unwrap_or(i64::MAX);
        if let Some((last, at)) = &self.last
            && last == host
            && now_ms.saturating_sub(*at) < every
        {
            return None;
        }
        self.last = Some((host.clone(), now_ms));
        Some(host.clone())
    }

    /// A new room: nothing tried yet.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// An offer taken in a room, waiting for its download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// The title and file.
    pub title: TitleFile,
    /// Its torrent.
    pub info_hash: InfoHash,
    /// Its size.
    pub size: u64,
    /// Its title's name, to say it's in the collection.
    pub title_text: String,
}

fn kind_text(k: MediaKind) -> &'static str {
    match k {
        MediaKind::Movie => "movie",
        MediaKind::Series => "tv",
    }
}

/// Records an offer taken (replacing an earlier row for the same torrent).
///
/// # Errors
/// The database's error.
pub async fn record(db: &Db, share: &Share, now_ms: i64) -> Result<(), cv_app_api::DbError> {
    let s = share.clone();
    db.call(move |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO party_share (info_hash, size, fingerprint, kind, tmdb_id, season, episode, name,
             title, year, accepted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            cv_db::rusqlite::params![
                s.info_hash.0.as_slice(),
                i64::try_from(s.size).unwrap_or(i64::MAX),
                s.title.fingerprint.0.as_slice(),
                kind_text(s.title.kind),
                i64::try_from(s.title.tmdb.get()).unwrap_or(i64::MAX),
                s.title.episode.map(SeasonEpisode::season),
                s.title.episode.map(SeasonEpisode::episode),
                s.name,
                s.title_text,
                s.year,
                now_ms,
            ],
        )
        .map(|_| ())
    })
    .await
}

/// The offers taken and not yet linked. A row that doesn't read back (changed by hand) is skipped.
///
/// # Errors
/// The database's error.
pub async fn pending(db: &Db) -> Result<Vec<Pending>, cv_app_api::DbError> {
    db.call(|conn| {
        let mut q = conn.prepare(
            "SELECT info_hash, size, fingerprint, kind, tmdb_id, season, episode, title FROM party_share
             ORDER BY accepted_at",
        )?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, Vec<u8>>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<u16>>(5)?,
                r.get::<_, Option<u16>>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (hash, size, fp, kind, tmdb, season, episode, title_text) = row?;
            if let Some(p) = read_row(&hash, size, &fp, &kind, tmdb, season, episode, title_text) {
                out.push(p);
            }
        }
        Ok(out)
    })
    .await
}

#[allow(clippy::too_many_arguments, reason = "one row's columns")]
fn read_row(
    hash: &[u8],
    size: i64,
    fp: &[u8],
    kind: &str,
    tmdb: i64,
    season: Option<u16>,
    episode: Option<u16>,
    title_text: String,
) -> Option<Pending> {
    let kind = match kind {
        "movie" => MediaKind::Movie,
        "tv" => MediaKind::Series,
        _ => return None,
    };
    let episode = match (season, episode) {
        (Some(s), Some(e)) => Some(SeasonEpisode::new(s, e).ok()?),
        (None, None) => None,
        _ => return None,
    };
    Some(Pending {
        title: TitleFile {
            kind,
            tmdb: TmdbId::new(u64::try_from(tmdb).ok()?).ok()?,
            episode,
            fingerprint: Fingerprint(fp.try_into().ok()?),
        },
        info_hash: InfoHash(hash.try_into().ok()?),
        size: u64::try_from(size).ok()?,
        title_text,
    })
}

/// Forgets an offer once its file is linked (only after the link committed).
///
/// # Errors
/// The database's error.
pub async fn forget(db: &Db, hash: InfoHash) -> Result<(), cv_app_api::DbError> {
    db.call(move |conn| {
        conn.execute("DELETE FROM party_share WHERE info_hash = ?1", [hash.0.as_slice()])
            .map(|_| ())
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests")]
mod tests {
    use super::*;

    fn title(fp: u8, episode: Option<(u16, u16)>) -> TitleFile {
        TitleFile {
            kind: if episode.is_some() {
                MediaKind::Series
            } else {
                MediaKind::Movie
            },
            tmdb: TmdbId::new(603).unwrap(),
            episode: episode.map(|(s, e)| SeasonEpisode::new(s, e).unwrap()),
            fingerprint: Fingerprint([fp; 32]),
        }
    }

    fn offer(fp: u8, size: u64) -> ShareOffer {
        ShareOffer {
            title: title(fp, None),
            info_hash: InfoHash([fp; 20]),
            size,
            name: "Film.2020.mkv".into(),
            title_text: "Film".into(),
            year: Some(2020),
        }
    }

    #[test]
    fn an_offer_is_checked_as_a_peer_checks_it() {
        assert!(offer_to_share(&offer(1, 1000)).is_some());
        assert!(offer_to_share(&offer(1, 0)).is_none(), "an empty file");
        let mut no_name = offer(1, 1000);
        no_name.name = "   ".into();
        assert!(offer_to_share(&no_name).is_none(), "a name with nothing visible");
        let mut bad_year = offer(1, 1000);
        bad_year.year = Some(12);
        assert!(offer_to_share(&bad_year).is_none(), "a year out of range");
    }

    #[test]
    fn cards_name_the_episode() {
        let mut s = offer_to_share(&offer(1, 10)).unwrap();
        assert_eq!(card_label(&s), "Film");
        s.title = to_link(&title(1, Some((2, 5))));
        assert_eq!(card_label(&s), "Film S2 E5");
        s.title_text.clear();
        assert_eq!(card_label(&s), "Film.2020.mkv S2 E5");
    }

    #[test]
    fn offers_keep_the_newest_per_file_up_to_the_cap() {
        let mut offers = Vec::new();
        keep_offer(&mut offers, offer_to_share(&offer(1, 10)).unwrap());
        let mut newer = offer_to_share(&offer(1, 10)).unwrap();
        newer.name = "Film.Newer.mkv".into();
        keep_offer(&mut offers, newer.clone());
        assert_eq!(offers, vec![newer]);
        for i in 0..600u32 {
            let mut o = offer(2, 10);
            o.title.fingerprint = Fingerprint({
                let mut b = [0; 32];
                b[..4].copy_from_slice(&i.to_le_bytes());
                b
            });
            keep_offer(&mut offers, offer_to_share(&o).unwrap());
        }
        assert_eq!(offers.len(), OFFERS_KEPT);
        let link = to_link(&title(9, None));
        assert!(offer_for(&offers, &link, 10).is_none());
    }

    #[test]
    fn the_follower_opens_a_new_source_once_per_two_seconds() {
        let a = MediaSource::Channel(cv_room_protocol::media::Channel {
            id: "News.uk".parse().unwrap(),
            stream: 0,
        });
        let b = MediaSource::Title(to_link(&title(3, None)));
        let mut f = Follower::default();
        assert_eq!(f.step(None, None, 0), None, "the host plays nothing shareable");
        assert_eq!(f.step(Some(&a), None, 0), Some(a.clone()));
        assert_eq!(f.step(Some(&a), None, 1999), None, "not yet again");
        assert_eq!(f.step(Some(&a), None, 2000), Some(a.clone()), "tried again after 2 s");
        assert_eq!(f.step(Some(&a), Some(&a), 9000), None, "we have it");
        assert_eq!(
            f.step(Some(&b), Some(&a), 9001),
            Some(b.clone()),
            "a new source at once"
        );
        f.reset();
        assert_eq!(f.step(Some(&b), None, 9002), Some(b));
    }
}
