// Several Web API helpers are kept as fallbacks / for future use, so unused items are expected.
#![allow(dead_code)]

//! Minimal Spotify Web API client (only the endpoints the app needs).
//! JSON is parsed into small private structs and converted straight into
//! `model` types, so the raw responses are dropped immediately.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::core::Core;
use crate::model::*;

const BASE: &str = "https://api.spotify.com/v1";

pub struct Api {
    core: Arc<Core>,
}

impl Api {
    pub fn new(core: Arc<Core>) -> Self {
        Self { core }
    }

    async fn token(&self) -> Result<String> {
        self.core.token().await
    }

    fn client(&self) -> &reqwest::Client {
        self.core.http()
    }

    async fn send(&self, method: reqwest::Method, url: &str) -> Result<reqwest::Response> {
        self.send_body(method, url, None).await
    }

    async fn send_body(
        &self,
        method: reqwest::Method,
        url: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<reqwest::Response> {
        let url = if url.starts_with("http") { url.to_string() } else { format!("{BASE}{url}") };
        for attempt in 0..4 {
            let token = self.token().await?;
            let req = self.client().request(method.clone(), &url).bearer_auth(&token);
            let req = match body {
                Some(b) => req.json(b),
                None => req.header("Content-Length", "0"),
            };
            let resp = req.send().await?;
            log::debug!("{method} {url} -> {}", resp.status());
            match resp.status().as_u16() {
                429 => {
                    let wait = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(2);
                    log::warn!("rate limited on {url}, retry-after {wait}s");
                    if wait > 10 {
                        bail!("{}", crate::i18n::trf("Spotify ogranicza zapytania (429), spróbuj za {} s", &[&wait]));
                    }
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                }
                401 if attempt == 0 => {
                    let _ = self.core.token().await;
                }
                s if (200..300).contains(&s) => return Ok(resp),
                s => {
                    let body = resp.text().await.unwrap_or_default();
                    bail!("HTTP {s} {url}: {}", body.chars().take(200).collect::<String>());
                }
            }
        }
        bail!("Too many retries: {url}")
    }

    async fn get<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        let resp = self.send(reqwest::Method::GET, url).await?;
        let bytes = resp.bytes().await?;
        serde_json::from_slice(&bytes).with_context(|| format!("parse {url}"))
    }

    /// Follows `next` links and collects all items (up to `max`).
    async fn get_all<T: DeserializeOwned>(&self, first: &str, max: usize) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut next = Some(first.to_string());
        while let Some(url) = next.take() {
            let page: Paging<Option<T>> = self.get(&url).await?;
            out.extend(page.items.into_iter().flatten());
            if out.len() < max {
                next = page.next;
            }
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- pages

    pub async fn me_name(&self) -> Result<Str> {
        let me: Me = self.get("/me").await?;
        Ok(me.display_name.unwrap_or(me.id).into())
    }

    pub async fn home(&self, name: Str) -> Result<HomePage> {
        let (recent, top_tracks, top_artists, playlists, releases) = tokio::join!(
            self.get::<Paging<Option<PlayHistory>>>("/me/player/recently-played?limit=50"),
            self.get::<Paging<Option<RTrack>>>("/me/top/tracks?limit=20&time_range=short_term"),
            self.get::<Paging<Option<RArtist>>>("/me/top/artists?limit=20"),
            self.get::<Paging<Option<RPlaylist>>>("/me/playlists?limit=50"),
            self.get::<NewReleases>("/browse/new-releases?limit=20"),
        );
        let mut recent_tracks: Vec<Track> = Vec::new();
        if let Ok(r) = recent {
            for h in r.items.into_iter().flatten() {
                if let Some(t) = h.track.into_track(None) {
                    if !recent_tracks.iter().any(|x| x.id == t.id) {
                        recent_tracks.push(t);
                    }
                }
            }
        }
        Ok(HomePage {
            greeting_name: name,
            recent: recent_tracks,
            top_tracks: top_tracks
                .map(|p| p.items.into_iter().flatten().filter_map(|t| t.into_track(None)).collect())
                .unwrap_or_default(),
            top_artists: top_artists
                .map(|p| p.items.into_iter().flatten().map(RArtist::into_card).collect())
                .unwrap_or_default(),
            playlists: playlists
                .map(|p| p.items.into_iter().flatten().map(RPlaylist::into_card).collect())
                .unwrap_or_default(),
            new_releases: releases
                .map(|r| r.albums.items.into_iter().flatten().map(RAlbum::into_card).collect())
                .unwrap_or_default(),
            recent_contexts: Vec::new(),
        })
    }

    pub async fn library(&self) -> Result<LibraryPage> {
        let (pl, al, ar) = tokio::join!(
            self.get_all::<RPlaylist>("/me/playlists?limit=50", 2000),
            self.get_all::<SavedAlbum>("/me/albums?limit=50", 2000),
            self.followed_artists(),
        );
        Ok(LibraryPage {
            playlists: pl?.into_iter().map(RPlaylist::into_card).collect(),
            albums: al.unwrap_or_default().into_iter().map(|a| a.album.into_card()).collect(),
            artists: ar.unwrap_or_default(),
            shows: Vec::new(),
        })
    }

    pub async fn library_extras(&self) -> Result<(Vec<Card>, Vec<Card>)> {
        let (al, ar) = tokio::join!(
            self.get_all::<SavedAlbum>("/me/albums?limit=50", 2000),
            self.followed_artists(),
        );
        Ok((
            al?.into_iter().map(|a| a.album.into_card()).collect(),
            ar.unwrap_or_default(),
        ))
    }

    async fn followed_artists(&self) -> Result<Vec<Card>> {
        let mut out = Vec::new();
        let mut next = Some(format!("{BASE}/me/following?type=artist&limit=50"));
        while let Some(url) = next.take() {
            let r: Followed = self.get(&url).await?;
            out.extend(r.artists.items.into_iter().flatten().map(RArtist::into_card));
            next = r.artists.next;
        }
        Ok(out)
    }

    /// Streams pages of tracks through `emit` so the UI shows the first
    /// page immediately while the rest is still downloading.
    pub async fn liked(&self, mut emit: impl FnMut(TrackListPage)) -> Result<()> {
        let mut page = TrackListPage {
            title: crate::i18n::tr("Polubione utwory").into(),
            subtitle: "".into(),
            kind_label: crate::i18n::tr("Playlista").into(),
            image: None,
            tracks: Arc::new(Vec::new()),
            loading_more: true,
        };
        let mut all: Vec<Track> = Vec::new();
        let mut next = Some(format!("{BASE}/me/tracks?limit=50"));
        while let Some(url) = next.take() {
            let p: Paging<Option<SavedTrack>> = self.get(&url).await?;
            if page.subtitle.is_empty() {
                page.subtitle = crate::i18n::trf("{} utworów", &[&p.total.unwrap_or(0)]).into();
            }
            all.extend(p.items.into_iter().flatten().filter_map(|s| s.track.into_track(None)));
            page.tracks = Arc::new(all.clone());
            next = p.next;
            page.loading_more = next.is_some();
            emit(page.clone());
        }
        Ok(())
    }

    pub async fn playlist(&self, id: &str, mut emit: impl FnMut(TrackListPage)) -> Result<()> {
        let meta: RPlaylistFull = self
            .get(&format!("/playlists/{id}?fields=name,description,images,owner(display_name),followers(total)"))
            .await?;
        let mut page = TrackListPage {
            title: meta.name.into(),
            subtitle: meta
                .owner
                .and_then(|o| o.display_name)
                .unwrap_or_default()
                .into(),
            kind_label: crate::i18n::tr("Playlista").into(),
            image: pick_image(&meta.images.unwrap_or_default(), 300),
            tracks: Arc::new(Vec::new()),
            loading_more: true,
        };
        let mut all: Vec<Track> = Vec::new();
        emit(page.clone());
        // New endpoint (2026) first, legacy one as fallback.
        let mut next = Some(format!("{BASE}/playlists/{id}/items?limit=50"));
        let mut tried_legacy = false;
        while let Some(url) = next.take() {
            let p: Paging<Option<PlaylistItem>> = match self.get(&url).await {
                Ok(p) => p,
                Err(e) if !tried_legacy && all.is_empty() => {
                    log::warn!("playlist items failed ({e}), trying legacy /tracks");
                    tried_legacy = true;
                    next = Some(format!("{BASE}/playlists/{id}/tracks?limit=50"));
                    continue;
                }
                Err(e) => return Err(e),
            };
            all.extend(
                p.items
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i.track.or(i.item))
                    .filter_map(|t| t.into_track(None)),
            );
            page.tracks = Arc::new(all.clone());
            next = p.next;
            page.loading_more = next.is_some();
            emit(page.clone());
        }
        Ok(())
    }

    pub async fn album(&self, id: &str) -> Result<TrackListPage> {
        let a: RAlbumFull = self.get(&format!("/albums/{id}")).await?;
        let small = pick_image(&a.images, 64);
        let ctx = AlbumCtx { id: a.id.clone().unwrap_or_default(), name: a.name.clone(), image: small };
        let mut tracks: Vec<Track> =
            a.tracks.items.into_iter().flatten().filter_map(|t| t.into_track(Some(&ctx))).collect();
        let mut next = a.tracks.next;
        while let Some(url) = next.take() {
            let p: Paging<Option<RTrack>> = self.get(&url).await?;
            tracks.extend(p.items.into_iter().flatten().filter_map(|t| t.into_track(Some(&ctx))));
            next = p.next;
        }
        let year = a.release_date.as_deref().unwrap_or("").get(..4).unwrap_or("").to_string();
        Ok(TrackListPage {
            title: a.name.into(),
            subtitle: crate::i18n::trf("{} • {} • {} utworów", &[&join_artists(&a.artists), &year, &tracks.len()]).into(),
            kind_label: match a.album_type.as_deref() {
                Some("single") => crate::i18n::tr("Singiel"),
                Some("compilation") => crate::i18n::tr("Kompilacja"),
                _ => crate::i18n::tr("Album"),
            }
            .into(),
            image: pick_image(&a.images, 300),
            tracks: Arc::new(tracks),
            loading_more: false,
        })
    }

    pub async fn artist(&self, id: &str) -> Result<ArtistPage> {
        let (u1, u2, u3) = (
            format!("/artists/{id}"),
            format!("/artists/{id}/top-tracks?market=from_token"),
            format!("{BASE}/artists/{id}/albums?include_groups=album,single,compilation&limit=50"),
        );
        let (a, top, all_albums) = tokio::join!(
            self.get::<RArtistFull>(&u1),
            self.get::<TopTracks>(&u2),
            self.get_all::<RAlbum>(&u3, 200),
        );
        let a = a?;
        let (mut albums, mut singles) = (Vec::new(), Vec::new());
        for al in all_albums.unwrap_or_default() {
            if al.album_type.as_deref() == Some("album") || al.album_type.as_deref() == Some("compilation") {
                albums.push(al.into_card());
            } else {
                singles.push(al.into_card());
            }
        }
        Ok(ArtistPage {
            name: a.name.into(),
            image: pick_image(&a.images, 300),
            followers: a.followers.map(|f| f.total).unwrap_or(0),
            top_tracks: top
                .map(|t| t.tracks.into_iter().filter_map(|t| t.into_track(None)).collect())
                .unwrap_or_default(),
            albums,
            singles,
            related: Vec::new(),
            bio: "".into(),
        })
    }

    pub async fn search(&self, q: &str) -> Result<SearchPage> {
        let enc: String = url_encode(q);
        let r: SearchResult = self
            .get(&format!("/search?q={enc}&type=track,artist,album,playlist,show&limit=10"))
            .await?;
        Ok(SearchPage {
            query: q.into(),
            tracks: r
                .tracks
                .map(|p| p.items.into_iter().flatten().filter_map(|t| t.into_track(None)).collect())
                .unwrap_or_default(),
            artists: r
                .artists
                .map(|p| p.items.into_iter().flatten().map(RArtist::into_card).collect())
                .unwrap_or_default(),
            albums: r
                .albums
                .map(|p| p.items.into_iter().flatten().map(RAlbum::into_card).collect())
                .unwrap_or_default(),
            playlists: r
                .playlists
                .map(|p| p.items.into_iter().flatten().map(RPlaylist::into_card).collect())
                .unwrap_or_default(),
            shows: r
                .shows
                .map(|p| {
                    p.items
                        .into_iter()
                        .flatten()
                        .map(|s| Card {
                            kind: CardKind::Show,
                            id: s.id.into(),
                            title: s.name.into(),
                            subtitle: crate::i18n::trf("Podcast • {}", &[&s.publisher.unwrap_or_default()]).into(),
                            image: pick_image(&s.images, 160),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    pub async fn is_saved(&self, track_id: &str) -> Result<bool> {
        let v: Vec<bool> = self.get(&format!("/me/tracks/contains?ids={track_id}")).await?;
        Ok(v.first().copied().unwrap_or(false))
    }

    pub async fn set_saved(&self, track_id: &str, saved: bool) -> Result<()> {
        let m = if saved { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        self.send(m, &format!("/me/tracks?ids={track_id}")).await?;
        Ok(())
    }

    /// Creates a private playlist and returns its id.
    pub async fn create_playlist(&self, name: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Created {
            id: String,
        }
        let body = serde_json::json!({ "name": name, "public": false });
        let resp = match self.send_body(reqwest::Method::POST, "/me/playlists", Some(&body)).await {
            Ok(r) => r,
            Err(e) => {
                // Older path: /users/{id}/playlists
                log::warn!("POST /me/playlists failed ({e}), trying /users/{{id}}/playlists");
                let me: Me = self.get("/me").await?;
                self.send_body(reqwest::Method::POST, &format!("/users/{}/playlists", me.id), Some(&body))
                    .await?
            }
        };
        let c: Created = serde_json::from_slice(&resp.bytes().await?)?;
        Ok(c.id)
    }

    pub async fn add_to_playlist(&self, playlist_id: &str, track_uri: &str) -> Result<()> {
        let body = serde_json::json!({ "uris": [track_uri] });
        if self
            .send_body(reqwest::Method::POST, &format!("/playlists/{playlist_id}/items"), Some(&body))
            .await
            .is_err()
        {
            self.send_body(reqwest::Method::POST, &format!("/playlists/{playlist_id}/tracks"), Some(&body))
                .await?;
        }
        Ok(())
    }

    pub async fn saved_shows(&self) -> Result<Vec<Card>> {
        #[derive(Deserialize)]
        struct SavedShow {
            show: RShow,
        }
        #[derive(Deserialize)]
        struct RShow {
            id: String,
            name: String,
            publisher: Option<String>,
            #[serde(default)]
            images: Vec<RImage>,
        }
        let shows = self.get_all::<SavedShow>("/me/shows?limit=50", 500).await?;
        Ok(shows
            .into_iter()
            .map(|s| Card {
                kind: CardKind::Show,
                id: s.show.id.into(),
                title: s.show.name.into(),
                subtitle: crate::i18n::trf("Podcast • {}", &[&s.show.publisher.unwrap_or_default()]).into(),
                image: pick_image(&s.show.images, 160),
            })
            .collect())
    }

    pub async fn rename_playlist(&self, id: &str, name: &str) -> Result<()> {
        let body = serde_json::json!({ "name": name });
        self.send_body(reqwest::Method::PUT, &format!("/playlists/{id}"), Some(&body)).await?;
        Ok(())
    }

    /// Removing a playlist from your library = unfollowing it (also for your own ones).
    pub async fn delete_playlist(&self, id: &str) -> Result<()> {
        self.send(reqwest::Method::DELETE, &format!("/playlists/{id}/followers")).await?;
        Ok(())
    }

    pub async fn remove_from_playlist(&self, id: &str, track_uri: &str) -> Result<()> {
        let new = serde_json::json!({ "items": [{ "uri": track_uri }] });
        if self.send_body(reqwest::Method::DELETE, &format!("/playlists/{id}/items"), Some(&new)).await.is_err() {
            let old = serde_json::json!({ "tracks": [{ "uri": track_uri }] });
            self.send_body(reqwest::Method::DELETE, &format!("/playlists/{id}/tracks"), Some(&old)).await?;
        }
        Ok(())
    }

    pub async fn move_in_playlist(&self, id: &str, from: usize, insert_before: usize) -> Result<()> {
        let body = serde_json::json!({ "range_start": from, "insert_before": insert_before, "range_length": 1 });
        if self.send_body(reqwest::Method::PUT, &format!("/playlists/{id}/items"), Some(&body)).await.is_err() {
            self.send_body(reqwest::Method::PUT, &format!("/playlists/{id}/tracks"), Some(&body)).await?;
        }
        Ok(())
    }

    pub async fn set_following(&self, kind: CardKind, id: &str, follow: bool) -> Result<()> {
        let m = if follow { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        let url = match kind {
            CardKind::Artist => format!("/me/following?type=artist&ids={id}"),
            CardKind::Album => format!("/me/albums?ids={id}"),
            CardKind::Playlist => format!("/playlists/{id}/followers"),
            CardKind::Show => format!("/me/shows?ids={id}"),
        };
        self.send(m, &url).await?;
        Ok(())
    }

    pub async fn fetch_bytes(&self, url: &str) -> Result<Vec<u8>> {
        Ok(self.client().get(url).send().await?.error_for_status()?.bytes().await?.to_vec())
    }
}

// -------------------------------------------------------------- helpers

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Picks the smallest image that is at least `min` px wide (Spotify lists them big → small).
fn pick_image(images: &[RImage], min: u32) -> Option<Str> {
    let mut best: Option<&RImage> = None;
    for img in images {
        let w = img.width.unwrap_or(0);
        match best {
            None => best = Some(img),
            Some(b) => {
                let bw = b.width.unwrap_or(0);
                if (w >= min && (bw < min || w < bw)) || (bw < min && w > bw) {
                    best = Some(img);
                }
            }
        }
    }
    best.map(|i| i.url.as_str().into())
}

fn join_artists(a: &[RArtistSimple]) -> String {
    a.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
}

struct AlbumCtx {
    id: String,
    name: String,
    image: Option<Str>,
}

// ---------------------------------------------------------- raw JSON types

#[derive(Deserialize)]
struct Paging<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
    next: Option<String>,
    total: Option<u64>,
}

#[derive(Deserialize)]
struct Me {
    id: String,
    display_name: Option<String>,
}

#[derive(Deserialize, Clone)]
struct RImage {
    url: String,
    width: Option<u32>,
}

#[derive(Deserialize)]
struct RArtistSimple {
    id: Option<String>,
    name: String,
}

#[derive(Deserialize)]
struct RAlbum {
    id: Option<String>,
    name: String,
    #[serde(default)]
    images: Vec<RImage>,
    #[serde(default)]
    artists: Vec<RArtistSimple>,
    album_type: Option<String>,
    release_date: Option<String>,
}

impl RAlbum {
    fn into_card(self) -> Card {
        let year = self.release_date.as_deref().and_then(|d| d.get(..4)).unwrap_or("");
        Card {
            kind: CardKind::Album,
            id: self.id.unwrap_or_default().into(),
            subtitle: if year.is_empty() {
                join_artists(&self.artists).into()
            } else {
                format!("{year} • {}", join_artists(&self.artists)).into()
            },
            image: pick_image(&self.images, 160),
            title: self.name.into(),
        }
    }
}

#[derive(Deserialize)]
struct RAlbumFull {
    id: Option<String>,
    name: String,
    #[serde(default)]
    images: Vec<RImage>,
    #[serde(default)]
    artists: Vec<RArtistSimple>,
    album_type: Option<String>,
    release_date: Option<String>,
    tracks: Paging<Option<RTrack>>,
}

#[derive(Deserialize)]
struct RTrack {
    id: Option<String>,
    uri: Option<String>,
    name: String,
    #[serde(default)]
    duration_ms: u32,
    #[serde(default)]
    artists: Vec<RArtistSimple>,
    album: Option<RAlbum>,
    #[serde(default)]
    explicit: bool,
    #[serde(rename = "type")]
    kind: Option<String>,
    is_local: Option<bool>,
}

impl RTrack {
    fn into_track(self, ctx: Option<&AlbumCtx>) -> Option<Track> {
        if self.is_local == Some(true) || self.kind.as_deref().is_some_and(|k| k != "track") {
            return None;
        }
        let id = self.id?;
        let (album, album_id, image) = match (self.album, ctx) {
            (Some(a), _) => (a.name, a.id, pick_image(&a.images, 64)),
            (None, Some(c)) => (c.name.clone(), Some(c.id.clone()), c.image.clone()),
            (None, None) => (String::new(), None, None),
        };
        Some(Track {
            uri: self.uri.unwrap_or_else(|| format!("spotify:track:{id}")).into(),
            id: id.into(),
            name: self.name.into(),
            artists: join_artists(&self.artists).into(),
            artist_id: self.artists.first().and_then(|a| a.id.clone()).map(Into::into),
            album: album.into(),
            album_id: album_id.map(Into::into),
            duration_ms: self.duration_ms,
            image,
            explicit: self.explicit,
        })
    }
}

#[derive(Deserialize)]
struct RArtist {
    id: String,
    name: String,
    #[serde(default)]
    images: Vec<RImage>,
}

impl RArtist {
    fn into_card(self) -> Card {
        Card {
            kind: CardKind::Artist,
            id: self.id.into(),
            title: self.name.into(),
            subtitle: crate::i18n::tr("Wykonawca").into(),
            image: pick_image(&self.images, 160),
        }
    }
}

#[derive(Deserialize)]
struct Followers {
    total: u64,
}

#[derive(Deserialize)]
struct RArtistFull {
    name: String,
    #[serde(default)]
    images: Vec<RImage>,
    followers: Option<Followers>,
}

#[derive(Deserialize)]
struct Owner {
    display_name: Option<String>,
}

#[derive(Deserialize)]
struct RPlaylist {
    id: String,
    name: String,
    images: Option<Vec<RImage>>,
    owner: Option<Owner>,
}

impl RPlaylist {
    fn into_card(self) -> Card {
        Card {
            kind: CardKind::Playlist,
            id: self.id.into(),
            title: self.name.into(),
            subtitle: crate::i18n::trf("Playlista • {}", &[&self.owner.and_then(|o| o.display_name).unwrap_or_default()])
            .into(),
            image: pick_image(&self.images.unwrap_or_default(), 160),
        }
    }
}

#[derive(Deserialize)]
struct RPlaylistFull {
    name: String,
    images: Option<Vec<RImage>>,
    owner: Option<Owner>,
}

#[derive(Deserialize)]
struct PlaylistItem {
    track: Option<RTrack>,
    item: Option<RTrack>,
}

#[derive(Deserialize)]
struct SavedTrack {
    track: RTrack,
}

#[derive(Deserialize)]
struct SavedAlbum {
    album: RAlbum,
}

#[derive(Deserialize)]
struct PlayHistory {
    track: RTrack,
}

#[derive(Deserialize)]
struct Followed {
    artists: Paging<Option<RArtist>>,
}

#[derive(Deserialize)]
struct NewReleases {
    albums: Paging<Option<RAlbum>>,
}

#[derive(Deserialize)]
struct TopTracks {
    tracks: Vec<RTrack>,
}

#[derive(Deserialize)]
struct SearchResult {
    tracks: Option<Paging<Option<RTrack>>>,
    artists: Option<Paging<Option<RArtist>>>,
    albums: Option<Paging<Option<RAlbum>>>,
    playlists: Option<Paging<Option<RPlaylist>>>,
    shows: Option<Paging<Option<RShowSimple>>>,
}

#[derive(Deserialize)]
struct RShowSimple {
    id: String,
    name: String,
    publisher: Option<String>,
    #[serde(default)]
    images: Vec<RImage>,
}
