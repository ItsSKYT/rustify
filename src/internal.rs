//! Spotify's internal API (the one the official client uses), on top of Rustify's own core.
//! Library, playlists, albums, artists, podcasts, liked songs, search, radio and lyrics.
//! Responses are protobuf (decoded with the generated types in `crate::proto`) or JSON.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use protobuf::{EnumOrUnknown, Message};

use crate::core::{Core, b62_to_gid, gid_to_b62, hex, split_uri, urlencode};
use crate::model::*;
use crate::proto::extended_metadata::{BatchedEntityRequest, BatchedExtensionResponse, EntityRequest, ExtensionQuery};
use crate::proto::extension_kind::ExtensionKind;
use crate::proto::metadata as pm;
use crate::proto::playlist4_external as pl4;

const BATCH: usize = 200;

// ------------------------------------------------------------------ small helpers

fn file_url(file_id: &[u8]) -> Option<Str> {
    (!file_id.is_empty()).then(|| format!("https://i.scdn.co/image/{}", hex(file_id)).into())
}

/// Picks an image of the preferred size (DEFAULT ≈ 300px, SMALL ≈ 64px) from a list.
fn pick(images: &[pm::Image], prefer: pm::image::Size) -> Option<Str> {
    images
        .iter()
        .find(|i| i.size() == prefer)
        .or_else(|| images.iter().find(|i| i.size() == pm::image::Size::DEFAULT))
        .or_else(|| images.first())
        .and_then(|i| file_url(i.file_id()))
}

fn album_images(a: &pm::Album) -> Vec<pm::Image> {
    if a.cover_group.is_some() && !a.cover_group.image.is_empty() {
        a.cover_group.image.clone()
    } else {
        a.cover.clone()
    }
}

fn b62(gid: &[u8]) -> Str {
    gid_to_b62(gid).unwrap_or_default().into()
}

fn uri_of(kind: &str, gid: &[u8]) -> Str {
    format!("spotify:{kind}:{}", gid_to_b62(gid).unwrap_or_default()).into()
}

fn join_names(artists: &[pm::Artist]) -> String {
    artists.iter().map(|a| a.name()).collect::<Vec<_>>().join(", ")
}

fn convert_track(t: &pm::Track) -> Option<Track> {
    let id = gid_to_b62(t.gid())?;
    let album = t.album.get_or_default();
    Some(Track {
        uri: format!("spotify:track:{id}").into(),
        id: id.into(),
        name: t.name().into(),
        artists: join_names(&t.artist).into(),
        artist_id: t.artist.first().map(|a| b62(a.gid())),
        album: album.name().into(),
        album_id: (!album.gid().is_empty()).then(|| b62(album.gid())),
        duration_ms: t.duration().max(0) as u32,
        image: pick(&album_images(album), pm::image::Size::SMALL),
        explicit: t.explicit(),
    })
}

fn album_card(a: &pm::Album) -> Card {
    let year = a.date.get_or_default().year();
    let artists = join_names(&a.artist);
    Card {
        kind: CardKind::Album,
        id: b62(a.gid()),
        title: a.name().into(),
        subtitle: if year > 0 { format!("{year} • {artists}").into() } else { artists.into() },
        image: pick(&album_images(a), pm::image::Size::DEFAULT),
    }
}

fn artist_card(a: &pm::Artist) -> Card {
    let image = if a.portrait_group.is_some() && !a.portrait_group.image.is_empty() {
        pick(&a.portrait_group.image, pm::image::Size::DEFAULT)
    } else {
        pick(&a.portrait, pm::image::Size::DEFAULT)
    };
    Card { kind: CardKind::Artist, id: b62(a.gid()), title: a.name().into(), subtitle: crate::i18n::tr("Wykonawca").into(), image }
}

// ------------------------------------------------------------------ batched metadata

/// Fetches many entities of one kind with one extended-metadata request per batch.
async fn batch_raw(core: &Core, kind: ExtensionKind, uris: &[String]) -> Result<HashMap<String, Vec<u8>>> {
    let mut out = HashMap::with_capacity(uris.len());
    for chunk in uris.chunks(BATCH) {
        let req = BatchedEntityRequest {
            entity_request: chunk
                .iter()
                .map(|u| EntityRequest {
                    entity_uri: u.clone(),
                    query: vec![ExtensionQuery { extension_kind: EnumOrUnknown::new(kind), ..Default::default() }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let bytes = core
            .post_protobuf("/extended-metadata/v0/extended-metadata", req.write_to_bytes()?)
            .await?;
        let res = BatchedExtensionResponse::parse_from_bytes(&bytes)?;
        for arr in res.extended_metadata {
            for d in arr.extension_data {
                if let Some(any) = d.extension_data.into_option() {
                    out.insert(d.entity_uri, any.value);
                }
            }
        }
    }
    Ok(out)
}

async fn batch<M: Message>(core: &Core, kind: ExtensionKind, uris: &[String]) -> Result<Vec<(String, M)>> {
    let raw = batch_raw(core, kind, uris).await?;
    Ok(uris
        .iter()
        .filter_map(|u| raw.get(u).and_then(|b| M::parse_from_bytes(b).ok()).map(|m| (u.clone(), m)))
        .collect())
}

pub async fn tracks(core: &Core, uris: &[String]) -> Result<Vec<Track>> {
    let uris: Vec<String> = uris.iter().filter(|u| u.starts_with("spotify:track:")).cloned().collect();
    Ok(batch::<pm::Track>(core, ExtensionKind::TRACK_V4, &uris).await?.iter().filter_map(|(_, t)| convert_track(t)).collect())
}

async fn albums(core: &Core, uris: &[String]) -> Result<Vec<Card>> {
    Ok(batch::<pm::Album>(core, ExtensionKind::ALBUM_V4, uris).await?.iter().map(|(_, a)| album_card(a)).collect())
}

async fn artists(core: &Core, uris: &[String]) -> Result<Vec<Card>> {
    Ok(batch::<pm::Artist>(core, ExtensionKind::ARTIST_V4, uris).await?.iter().map(|(_, a)| artist_card(a)).collect())
}

async fn one<M: Message>(core: &Core, kind: ExtensionKind, uri: &str) -> Result<M> {
    batch::<M>(core, kind, &[uri.to_string()])
        .await?
        .pop()
        .map(|(_, m)| m)
        .ok_or_else(|| anyhow!("{}", crate::i18n::trf("Spotify nie zwrócił danych dla {}", &[&uri])))
}

/// Loads tracks in chunks and reports progress so the UI shows the first ones quickly.
async fn stream_tracks(
    core: &Core,
    uris: Vec<String>,
    mut page: TrackListPage,
    emit: &mut impl FnMut(TrackListPage),
) -> Result<()> {
    let mut all = Vec::with_capacity(uris.len());
    let chunks: Vec<&[String]> = uris.chunks(BATCH).collect();
    let n = chunks.len();
    for (i, chunk) in chunks.into_iter().enumerate() {
        all.extend(tracks(core, chunk).await?);
        page.tracks = Arc::new(all.clone());
        page.loading_more = i + 1 < n;
        emit(page.clone());
    }
    if n == 0 {
        page.loading_more = false;
        emit(page);
    }
    Ok(())
}

// ------------------------------------------------------------------ playlists

fn playlist_id_from(uri: &str) -> Option<&str> {
    uri.rsplit_once("playlist:").map(|(_, id)| id).filter(|id| id.len() == 22)
}

async fn raw_playlist(core: &Core, id: &str) -> Result<pl4::SelectedListContent> {
    let bytes = core.get_protobuf(&format!("/playlist/v2/playlist/{id}")).await?;
    Ok(pl4::SelectedListContent::parse_from_bytes(&bytes)?)
}

fn playlist_picture(pic: &[u8]) -> Option<Str> {
    (pic.len() == 20).then(|| format!("https://i.scdn.co/image/{}", hex(pic)).into())
}

fn list_image(a: &pl4::ListAttributes) -> Option<Str> {
    playlist_picture(a.picture()).or_else(|| {
        // Spotify-generated playlists (On Repeat, Radio, mixes) carry ready-made image URLs.
        let pick = |name: &str| a.picture_size.iter().find(|p| p.target_name() == name).map(|p| p.url().to_string());
        pick("default")
            .or_else(|| pick("large"))
            .or_else(|| a.picture_size.first().map(|p| p.url().to_string()))
            .filter(|u| !u.is_empty())
            .map(Into::into)
    })
}

/// Human friendly owner label: hides random user ids like `31yh7ruv236fb...`.
pub fn owner_label(owner: &str, me: &str) -> String {
    if owner.eq_ignore_ascii_case("spotify") {
        "Spotify".into()
    } else if owner == me || owner.is_empty() {
        owner.into()
    } else if owner.len() >= 20 && owner.chars().all(|c| c.is_ascii_alphanumeric()) {
        String::new()
    } else {
        owner.into()
    }
}

/// Spotify album cover URLs encode their size; swap the 64px variant for the 300px one.
fn big_cover(url: &str) -> Str {
    url.replace("ab67616d00004851", "ab67616d00001e02").into()
}

fn item_uris(p: &pl4::SelectedListContent, prefix: &str) -> Vec<String> {
    p.contents.get_or_default().items.iter().map(|it| it.uri().to_string()).filter(|u| u.starts_with(prefix)).collect()
}

pub async fn playlist(core: &Core, id: &str, mut emit: impl FnMut(TrackListPage)) -> Result<()> {
    let msg = raw_playlist(core, id).await?;
    let attrs = msg.attributes.get_or_default();
    let uris = item_uris(&msg, "spotify:track:");
    let mut image = list_image(attrs);
    if image.is_none() {
        if let Some(first) = uris.first() {
            if let Ok(t) = tracks(core, std::slice::from_ref(first)).await {
                image = t.first().and_then(|t| t.image.clone()).map(|u| big_cover(&u));
            }
        }
    }
    let o = owner_label(msg.owner_username(), core.username());
    let page = TrackListPage {
        title: attrs.name().into(),
        subtitle: if o.is_empty() {
            crate::i18n::trf("{} utworów", &[&uris.len()]).into()
        } else {
            crate::i18n::trf("{} • {} utworów", &[&o, &uris.len()]).into()
        },
        kind_label: crate::i18n::tr("Playlista").into(),
        image,
        tracks: Arc::new(Vec::new()),
        loading_more: true,
    };
    emit(page.clone());
    stream_tracks(core, uris, page, &mut emit).await
}

/// The user's playlists (sidebar / library), straight from the rootlist.
/// Folders and anything unparseable are skipped; missing names/covers are filled in.
pub async fn rootlist(core: &Core) -> Result<Vec<Card>> {
    let bytes = core
        .get_protobuf(&format!(
            "/playlist/v2/user/{}/rootlist?decorate=revision,attributes,length,owner,capabilities,status_code&from=0&length=1000",
            core.username()
        ))
        .await?;
    let msg = pl4::SelectedListContent::parse_from_bytes(&bytes)?;
    let contents = msg.contents.get_or_default();
    let me = core.username();
    let mut out = Vec::new();
    for (i, item) in contents.items.iter().enumerate() {
        let Some(id) = playlist_id_from(item.uri()) else { continue };
        let meta = contents.meta_items.get(i);
        let attrs = meta.map(|m| m.attributes.get_or_default());
        let name = attrs.map(|a| a.name()).unwrap_or("");
        let owner = meta.map(|m| m.owner_username()).unwrap_or("");
        let o = owner_label(owner, me);
        out.push(Card {
            kind: CardKind::Playlist,
            id: id.into(),
            title: if name.is_empty() { crate::i18n::tr("Playlista").into() } else { name.into() },
            subtitle: if o.is_empty() { crate::i18n::tr("Playlista").into() } else { crate::i18n::trf("Playlista • {}", &[&o]).into() },
            image: attrs.and_then(list_image),
        });
    }
    let missing: Vec<usize> = out
        .iter()
        .enumerate()
        .filter(|(_, c)| &*c.title == crate::i18n::tr("Playlista") || c.image.is_none())
        .map(|(i, _)| i)
        .take(120)
        .collect();
    let fetched = futures::future::join_all(missing.iter().map(|&i| {
        let id = out[i].id.clone();
        async move { (i, raw_playlist(core, &id).await.ok()) }
    }))
    .await;
    let mut first_tracks: Vec<(usize, String)> = Vec::new();
    for (i, p) in fetched {
        let Some(p) = p else { continue };
        let a = p.attributes.get_or_default();
        if !a.name().is_empty() {
            out[i].title = a.name().into();
        }
        if out[i].image.is_none() {
            out[i].image = list_image(a);
        }
        if out[i].image.is_none() {
            if let Some(u) = item_uris(&p, "spotify:track:").into_iter().next() {
                first_tracks.push((i, u));
            }
        }
    }
    if !first_tracks.is_empty() {
        let uris: Vec<String> = first_tracks.iter().map(|(_, u)| u.clone()).collect();
        if let Ok(list) = batch::<pm::Track>(core, ExtensionKind::TRACK_V4, &uris).await {
            let by_uri: HashMap<String, pm::Track> = list.into_iter().collect();
            for (i, u) in first_tracks {
                if let Some(t) = by_uri.get(&u) {
                    out[i].image = pick(&album_images(t.album.get_or_default()), pm::image::Size::DEFAULT);
                }
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ albums / artists

pub async fn album(core: &Core, id: &str) -> Result<TrackListPage> {
    let a: pm::Album = one(core, ExtensionKind::ALBUM_V4, &format!("spotify:album:{id}")).await?;
    let uris: Vec<String> = a.disc.iter().flat_map(|d| d.track.iter()).map(|t| uri_of("track", t.gid()).to_string()).collect();
    let tracks = tracks(core, &uris).await?;
    let year = a.date.get_or_default().year();
    Ok(TrackListPage {
        title: a.name().into(),
        subtitle: crate::i18n::trf("{} • {} • {} utworów", &[&join_names(&a.artist), &year, &tracks.len()]).into(),
        kind_label: match a.type_() {
            pm::album::Type::SINGLE => crate::i18n::tr("Singiel"),
            pm::album::Type::EP => crate::i18n::tr("EP"),
            pm::album::Type::COMPILATION => crate::i18n::tr("Kompilacja"),
            _ => crate::i18n::tr("Album"),
        }
        .into(),
        image: pick(&album_images(&a), pm::image::Size::DEFAULT),
        tracks: Arc::new(tracks),
        loading_more: false,
    })
}

fn strip_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").trim().to_string()
}

pub async fn artist(core: &Core, id: &str) -> Result<ArtistPage> {
    let a: pm::Artist = one(core, ExtensionKind::ARTIST_V4, &format!("spotify:artist:{id}")).await?;
    let top = a
        .top_track
        .iter()
        .find(|t| t.country() == core.country())
        .or_else(|| a.top_track.iter().find(|t| t.country().is_empty()))
        .or_else(|| a.top_track.first());
    let top_uris: Vec<String> =
        top.map(|t| t.track.iter().map(|tr| uri_of("track", tr.gid()).to_string()).collect()).unwrap_or_default();
    // Newest first: groups are listed oldest → newest.
    let firsts = |groups: &[pm::AlbumGroup]| -> Vec<String> {
        groups.iter().filter_map(|g| g.album.first()).map(|al| uri_of("album", al.gid()).to_string()).rev().take(40).collect()
    };
    let album_uris = firsts(&a.album_group);
    let single_uris = firsts(&a.single_group);
    let related_uris: Vec<String> = a.related.iter().take(12).map(|r| uri_of("artist", r.gid()).to_string()).collect();
    let (top, albums_c, singles_c, related) = tokio::join!(
        tracks(core, &top_uris),
        albums(core, &album_uris),
        albums(core, &single_uris),
        artists(core, &related_uris),
    );
    let card = artist_card(&a);
    let top = top.unwrap_or_default();
    let mut related = related.unwrap_or_default();
    if related.is_empty() {
        related = related_artists(core, id, &top).await;
    }
    Ok(ArtistPage {
        name: a.name().into(),
        image: card.image,
        followers: 0,
        top_tracks: top,
        albums: albums_c.unwrap_or_default(),
        singles: singles_c.unwrap_or_default(),
        related,
        bio: a.biography.first().map(|b| strip_html(b.text())).unwrap_or_default().into(),
    })
}

// ------------------------------------------------------------------ contexts (JSON)

/// Resolves a context (collection, show, search...) into item URIs, following page links.
async fn context_uris(core: &Core, uri: &str, max: usize) -> Result<Vec<String>> {
    let ctx = core.get_json(&format!("/context-resolve/v1/{uri}")).await?;
    let mut uris = Vec::new();
    let mut next: Vec<String> = Vec::new();
    let take_page = |page: &serde_json::Value, uris: &mut Vec<String>, next: &mut Vec<String>| {
        if let Some(tracks) = page.get("tracks").and_then(|t| t.as_array()) {
            uris.extend(tracks.iter().filter_map(|t| t.get("uri")?.as_str().map(str::to_string)));
        }
        let link = |k: &str| page.get(k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string);
        if let Some(n) = link("next_page_url") {
            next.push(n);
        }
        let empty = page.get("tracks").and_then(|t| t.as_array()).is_none_or(|t| t.is_empty());
        if empty {
            if let Some(u) = link("page_url") {
                next.push(u);
            }
        }
    };
    for page in ctx.get("pages").and_then(|p| p.as_array()).into_iter().flatten() {
        take_page(page, &mut uris, &mut next);
    }
    while let Some(url) = next.pop() {
        if uris.len() >= max {
            break;
        }
        let path = url.trim_start_matches("hm:/");
        let page = core.get_json(path).await?;
        take_page(&page, &mut uris, &mut next);
    }
    uris.truncate(max);
    Ok(uris)
}

// ------------------------------------------------------------------ liked songs / index

/// All track URIs in the user's "Liked Songs" (from the collection service, newest first).
pub async fn liked_uris(core: &Core) -> Result<Vec<String>> {
    Ok(crate::collection::read_set(core, "collection")
        .await?
        .into_iter()
        .map(|i| i.uri)
        .filter(|u| u.starts_with("spotify:track:"))
        .collect())
}

/// Track ids that are liked, and track ids contained in playlists the user owns.
pub async fn library_index(core: &Core) -> Result<(Vec<Str>, Vec<Str>)> {
    let liked: Vec<Str> = liked_uris(core)
        .await?
        .iter()
        .filter_map(|u| u.strip_prefix("spotify:track:").map(Str::from))
        .collect();
    let me = core.username().to_string();
    let bytes = core
        .get_protobuf(&format!(
            "/playlist/v2/user/{me}/rootlist?decorate=revision,attributes,length,owner,capabilities,status_code&from=0&length=1000"
        ))
        .await?;
    let msg = pl4::SelectedListContent::parse_from_bytes(&bytes)?;
    let contents = msg.contents.get_or_default();
    let own: Vec<String> = contents
        .items
        .iter()
        .enumerate()
        .filter(|(i, _)| contents.meta_items.get(*i).is_none_or(|m| m.owner_username() == me))
        .filter_map(|(_, it)| playlist_id_from(it.uri()).map(str::to_string))
        .collect();
    let lists = futures::future::join_all(own.iter().map(|id| raw_playlist(core, id))).await;
    let mut in_playlists: Vec<Str> = Vec::new();
    for p in lists.into_iter().flatten() {
        for u in item_uris(&p, "spotify:track:") {
            if let Some(id) = u.strip_prefix("spotify:track:") {
                in_playlists.push(id.into());
            }
        }
    }
    Ok((liked, in_playlists))
}

pub async fn liked(core: &Core, mut emit: impl FnMut(TrackListPage)) -> Result<()> {
    let uris = liked_uris(core).await?;
    let page = TrackListPage {
        title: crate::i18n::tr("Polubione utwory").into(),
        subtitle: crate::i18n::trf("{} utworów", &[&uris.len()]).into(),
        kind_label: crate::i18n::tr("Playlista").into(),
        image: None,
        tracks: Arc::new(Vec::new()),
        loading_more: true,
    };
    emit(page.clone());
    stream_tracks(core, uris, page, &mut emit).await
}

// ------------------------------------------------------------------ search / radio / lyrics

/// Search via the "search context"; albums and artists are derived from the matching tracks.
pub async fn search(core: &Core, q: &str) -> Result<SearchPage> {
    let enc = urlencode(q.trim()).replace("%20", "+");
    let uris: Vec<String> = context_uris(core, &format!("spotify:search:{enc}"), 50)
        .await?
        .into_iter()
        .filter(|u| u.starts_with("spotify:track:"))
        .collect();
    let tracks = tracks(core, &uris).await?;
    let mut album_uris: Vec<String> = Vec::new();
    let mut artist_uris: Vec<String> = Vec::new();
    for t in &tracks {
        if let Some(id) = &t.album_id {
            let u = format!("spotify:album:{id}");
            if !album_uris.contains(&u) && album_uris.len() < 12 {
                album_uris.push(u);
            }
        }
        if let Some(id) = &t.artist_id {
            let u = format!("spotify:artist:{id}");
            if !artist_uris.contains(&u) && artist_uris.len() < 12 {
                artist_uris.push(u);
            }
        }
    }
    let (albums_c, artists_c) = tokio::join!(albums(core, &album_uris), artists(core, &artist_uris));
    Ok(SearchPage {
        query: q.into(),
        tracks,
        artists: artists_c.unwrap_or_default(),
        albums: albums_c.unwrap_or_default(),
        playlists: Vec::new(),
        shows: Vec::new(),
    })
}

/// "Radio" for a track: Spotify's inspired-by mix playlist for that seed.
pub async fn radio(core: &Core, seed: &Track) -> Result<Vec<Track>> {
    let v = core.get_json(&format!("/inspiredby-mix/v2/seed_to_playlist/{}?response-format=json", seed.uri)).await?;
    let pl = v
        .get("mediaItems")
        .and_then(|m| m.as_array())
        .and_then(|a| a.first())
        .and_then(|i| i.get("uri"))
        .and_then(|u| u.as_str())
        .ok_or_else(|| anyhow!("{}", crate::i18n::tr("brak radia dla utworu").to_string()))?;
    let id = playlist_id_from(pl).ok_or_else(|| anyhow!("{}", crate::i18n::tr("nieznany format radia").to_string()))?;
    let msg = raw_playlist(core, id).await?;
    let mut uris = item_uris(&msg, "spotify:track:");
    uris.truncate(100);
    tracks(core, &uris).await
}

/// Lyrics for a track (shown in the app's lyrics view; never logged).
pub async fn lyrics(core: &Core, track_id: &str) -> Result<LyricsData> {
    let v = core
        .get_json(&format!("/color-lyrics/v2/track/{track_id}?format=json&vocalRemoval=false&market=from_token"))
        .await?;
    let l = v.get("lyrics").ok_or_else(|| anyhow!("brak tekstu"))?;
    let synced = l.get("syncType").and_then(|s| s.as_str()).is_some_and(|s| s.contains("LINE"));
    let lines = l
        .get("lines")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .map(|line| {
                    let start = line.get("startTimeMs").and_then(|s| s.as_str()).and_then(|s| s.parse().ok()).unwrap_or(0);
                    let words = line.get("words").and_then(|w| w.as_str()).unwrap_or("");
                    (start, Str::from(words))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(LyricsData {
        track_id: track_id.into(),
        lines,
        synced,
        provider: l.get("providerDisplayName").and_then(|p| p.as_str()).unwrap_or("").into(),
    })
}

// ------------------------------------------------------------------ podcasts

/// A podcast: episodes are returned as `Track`s (uri spotify:episode:...).
pub async fn show(core: &Core, id: &str) -> Result<TrackListPage> {
    let uri = format!("spotify:show:{id}");
    let s: Option<pm::Show> = one(core, ExtensionKind::SHOW_V4, &uri).await.ok();
    let mut ep_uris: Vec<String> = s
        .as_ref()
        .map(|s| s.episode.iter().map(|e| uri_of("episode", e.gid()).to_string()).collect())
        .unwrap_or_default();
    if ep_uris.is_empty() {
        // Same as the official client: resolve the show as a playback context.
        ep_uris = context_uris(core, &uri, 100).await?.into_iter().filter(|u| u.starts_with("spotify:episode:")).collect();
    }
    ep_uris.truncate(100);
    let eps = batch::<pm::Episode>(core, ExtensionKind::EPISODE_V4, &ep_uris).await?;
    let mut show_name = s.as_ref().map(|s| s.name().to_string()).unwrap_or_default();
    let mut show_cover = s.as_ref().and_then(|s| pick(&s.cover_image.image, pm::image::Size::DEFAULT));
    let mut out = Vec::new();
    for (_, e) in &eps {
        if show_name.is_empty() {
            show_name = e.show.get_or_default().name().to_string();
        }
        if show_cover.is_none() {
            show_cover = pick(&e.cover_image.image, pm::image::Size::DEFAULT);
        }
        let d = e.publish_time.get_or_default();
        let date = format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day());
        out.push(Track {
            id: b62(e.gid()),
            uri: uri_of("episode", e.gid()),
            name: e.name().into(),
            artists: format!("{show_name} • {date}").into(),
            artist_id: None,
            album: show_name.as_str().into(),
            album_id: None,
            duration_ms: e.duration().max(0) as u32,
            image: pick(&e.cover_image.image, pm::image::Size::SMALL),
            explicit: e.explicit(),
        });
    }
    let sequential = s.as_ref().is_some_and(|s| s.consumption_order() == pm::show::ConsumptionOrder::SEQUENTIAL);
    if !sequential {
        out.sort_by(|a, b| b.artists.cmp(&a.artists)); // "Name • YYYY-MM-DD": newest first
    }
    Ok(TrackListPage {
        title: show_name.as_str().into(),
        subtitle: s.as_ref().map(|s| s.publisher().to_string()).unwrap_or_default().into(),
        kind_label: crate::i18n::tr("Podcast").into(),
        image: show_cover,
        tracks: Arc::new(out),
        loading_more: false,
    })
}

async fn show_cards(core: &Core, uris: &[String]) -> Vec<Card> {
    let parsed = batch::<pm::Show>(core, ExtensionKind::SHOW_V4, uris).await.unwrap_or_default();
    let mut out = Vec::new();
    for u in uris {
        match parsed.iter().find(|(k, _)| k == u) {
            Some((_, s)) => out.push(Card {
                kind: CardKind::Show,
                id: b62(s.gid()),
                title: s.name().into(),
                subtitle: crate::i18n::trf("Podcast • {}", &[&s.publisher()]).into(),
                image: pick(&s.cover_image.image, pm::image::Size::DEFAULT),
            }),
            None => {
                let Some((_, id)) = split_uri(u) else { continue };
                if let Ok(p) = show(core, id).await {
                    out.push(Card {
                        kind: CardKind::Show,
                        id: id.into(),
                        title: p.title,
                        subtitle: crate::i18n::trf("Podcast • {}", &[&p.subtitle]).into(),
                        image: p.image,
                    });
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------ library / home

/// "Your Library" from internal services: rootlist + collection sets.
pub async fn library(core: &Core) -> Result<LibraryPage> {
    use crate::collection::read_set;
    let (pl, coll, art, shows) = tokio::join!(
        rootlist(core),
        read_set(core, "collection"),
        read_set(core, "artist"),
        read_set(core, "show"),
    );
    let album_uris: Vec<String> =
        coll.unwrap_or_default().into_iter().map(|i| i.uri).filter(|u| u.starts_with("spotify:album:")).collect();
    let artist_uris: Vec<String> = art.unwrap_or_default().into_iter().map(|i| i.uri).collect();
    let show_uris: Vec<String> = shows.unwrap_or_default().into_iter().map(|i| i.uri).collect();
    let (albums_c, artists_c, shows_c) =
        tokio::join!(albums(core, &album_uris), artists(core, &artist_uris), show_cards(core, &show_uris));
    Ok(LibraryPage {
        playlists: pl?,
        albums: albums_c.unwrap_or_default(),
        artists: artists_c.unwrap_or_default(),
        shows: shows_c,
    })
}

/// Recently played contexts (playlists, albums, artists) from the play-history service.
pub async fn recent_contexts(core: &Core) -> Result<Vec<Card>> {
    let v = core
        .get_json(&format!(
            "/recently-played/v3/user/{}/recently-played?format=json&limit=30&filter=default",
            core.username()
        ))
        .await?;
    let uris: Vec<String> = v
        .get("playContexts")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|c| c.get("uri")?.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let mut cards: Vec<Option<Card>> = vec![None; uris.len()];
    let mut album_idx = Vec::new();
    let mut artist_idx = Vec::new();
    let mut playlist_futs = Vec::new();
    for (i, u) in uris.iter().enumerate() {
        if let Some(id) = playlist_id_from(u) {
            let id = id.to_string();
            playlist_futs.push(async move { (i, id.clone(), raw_playlist(core, &id).await.ok()) });
        } else if u.starts_with("spotify:album:") {
            album_idx.push((i, u.clone()));
        } else if u.starts_with("spotify:artist:") {
            artist_idx.push((i, u.clone()));
        }
    }
    for (i, id, p) in futures::future::join_all(playlist_futs).await {
        let Some(p) = p else { continue };
        let a = p.attributes.get_or_default();
        let o = owner_label(p.owner_username(), core.username());
        cards[i] = Some(Card {
            kind: CardKind::Playlist,
            id: id.into(),
            title: if a.name().is_empty() { crate::i18n::tr("Playlista").into() } else { a.name().into() },
            subtitle: if o.is_empty() { crate::i18n::tr("Playlista").into() } else { crate::i18n::trf("Playlista • {}", &[&o]).into() },
            image: list_image(a),
        });
    }
    let al: Vec<String> = album_idx.iter().map(|(_, u)| u.clone()).collect();
    for ((i, _), c) in album_idx.iter().zip(albums(core, &al).await.unwrap_or_default()) {
        cards[*i] = Some(c);
    }
    let ar: Vec<String> = artist_idx.iter().map(|(_, u)| u.clone()).collect();
    for ((i, _), c) in artist_idx.iter().zip(artists(core, &ar).await.unwrap_or_default()) {
        cards[*i] = Some(c);
    }
    Ok(cards.into_iter().flatten().collect())
}

/// Home page: recent contexts + your library, reusing an already loaded library if given.
pub async fn home(core: &Core, name: Str, history: Vec<Track>, lib: Option<LibraryPage>) -> Result<HomePage> {
    let (recent, lib) = match lib {
        Some(l) => (recent_contexts(core).await, l),
        None => {
            let (r, l) = tokio::join!(recent_contexts(core), library_cached(core, false));
            (r, l?)
        }
    };
    Ok(HomePage {
        greeting_name: name,
        recent: history,
        top_tracks: Vec::new(),
        top_artists: lib.artists,
        playlists: lib.playlists,
        new_releases: lib.albums,
        recent_contexts: recent.unwrap_or_default(),
    })
}

/// Unused helper kept for id conversions in other modules.
#[allow(dead_code)]
pub fn gid_of(id: &str) -> Option<[u8; 16]> {
    b62_to_gid(id)
}

// ------------------------------------------------------------------ library cache

/// One shared, short-lived copy of the library: Home, Library and the sidebar all need it, and
/// loading it means ~200 requests. Concurrent callers wait for the same load instead of
/// starting their own (that is what used to trigger Spotify's "resource exhausted").
static LIB_CACHE: tokio::sync::Mutex<Option<(std::time::Instant, LibraryPage)>> = tokio::sync::Mutex::const_new(None);
const LIB_TTL: std::time::Duration = std::time::Duration::from_secs(120);

pub async fn library_cached(core: &Core, force: bool) -> Result<LibraryPage> {
    let mut guard = LIB_CACHE.lock().await;
    if !force {
        if let Some((at, lib)) = guard.as_ref() {
            if at.elapsed() < LIB_TTL {
                return Ok(lib.clone());
            }
        }
    }
    let lib = library(core).await?;
    *guard = Some((std::time::Instant::now(), lib.clone()));
    Ok(lib)
}

pub async fn invalidate_library() {
    *LIB_CACHE.lock().await = None;
}

// ------------------------------------------------------------------ playlist editing (playlist4 deltas)

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn item(uri: &str) -> pl4::Item {
    pl4::Item { uri: Some(uri.to_string()), ..Default::default() }
}

/// Applies ops to a playlist (`base` = "/playlist/v2/playlist/{id}") or to the rootlist
/// (`base` = "/playlist/v2/user/{user}/rootlist"), based on its current revision.
async fn apply_ops(core: &Core, base: &str, ops: Vec<pl4::Op>) -> Result<()> {
    let current = core.get_protobuf(&format!("{base}?decorate=revision&from=0&length=0")).await?;
    let current = pl4::SelectedListContent::parse_from_bytes(&current)?;
    let changes = pl4::ListChanges {
        base_revision: current.revision.clone(),
        deltas: vec![pl4::Delta {
            base_version: current.revision.clone(),
            ops,
            info: protobuf::MessageField::some(pl4::ChangeInfo {
                user: Some(core.username().to_string()),
                timestamp: Some(now_ms()),
                ..Default::default()
            }),
            ..Default::default()
        }],
        want_resulting_revisions: Some(false),
        want_sync_result: Some(false),
        nonces: vec![now_ms()],
        ..Default::default()
    };
    core.post_protobuf(&format!("{base}/changes"), changes.write_to_bytes()?).await?;
    Ok(())
}

fn rootlist_base(core: &Core) -> String {
    format!("/playlist/v2/user/{}/rootlist", urlencode(core.username()))
}

fn op(kind: pl4::op::Kind) -> pl4::Op {
    pl4::Op { kind: Some(EnumOrUnknown::new(kind)), ..Default::default() }
}

pub async fn playlist_add(core: &Core, id: &str, uris: &[String]) -> Result<()> {
    let mut o = op(pl4::op::Kind::ADD);
    o.add = protobuf::MessageField::some(pl4::Add {
        items: uris.iter().map(|u| item(u)).collect(),
        add_last: Some(true),
        ..Default::default()
    });
    apply_ops(core, &format!("/playlist/v2/playlist/{id}"), vec![o]).await
}

pub async fn playlist_remove(core: &Core, id: &str, uri: &str, index: Option<usize>) -> Result<()> {
    let base = format!("/playlist/v2/playlist/{id}");
    // Find the position of the item if the caller does not know it.
    let index = match index {
        Some(i) => i,
        None => {
            let p = raw_playlist(core, id).await?;
            p.contents
                .get_or_default()
                .items
                .iter()
                .position(|it| it.uri() == uri)
                .ok_or_else(|| anyhow!("{}", crate::i18n::tr("utworu nie ma na tej playliście").to_string()))?
        }
    };
    let mut o = op(pl4::op::Kind::REM);
    o.rem = protobuf::MessageField::some(pl4::Rem {
        from_index: Some(index as i32),
        length: Some(1),
        items: vec![item(uri)],
        ..Default::default()
    });
    apply_ops(core, &base, vec![o]).await
}

/// Moves one item; `insert_before` has the same meaning as in the Web API.
pub async fn playlist_move(core: &Core, id: &str, from: usize, insert_before: usize) -> Result<()> {
    let mut o = op(pl4::op::Kind::MOV);
    o.mov = protobuf::MessageField::some(pl4::Mov {
        from_index: Some(from as i32),
        length: Some(1),
        to_index: Some(insert_before as i32),
        ..Default::default()
    });
    apply_ops(core, &format!("/playlist/v2/playlist/{id}"), vec![o]).await
}

pub async fn playlist_rename(core: &Core, id: &str, name: &str) -> Result<()> {
    let mut o = op(pl4::op::Kind::UPDATE_LIST_ATTRIBUTES);
    o.update_list_attributes = protobuf::MessageField::some(pl4::UpdateListAttributes {
        new_attributes: protobuf::MessageField::some(pl4::ListAttributesPartialState {
            values: protobuf::MessageField::some(pl4::ListAttributes { name: Some(name.to_string()), ..Default::default() }),
            ..Default::default()
        }),
        ..Default::default()
    });
    apply_ops(core, &format!("/playlist/v2/playlist/{id}"), vec![o]).await?;
    invalidate_library().await;
    Ok(())
}

/// Adds a playlist (your own or another user's) to the top of your library.
pub async fn rootlist_add(core: &Core, playlist_uri: &str) -> Result<()> {
    let mut o = op(pl4::op::Kind::ADD);
    o.add = protobuf::MessageField::some(pl4::Add {
        items: vec![item(playlist_uri)],
        add_first: Some(true),
        from_index: Some(0),
        ..Default::default()
    });
    apply_ops(core, &rootlist_base(core), vec![o]).await?;
    invalidate_library().await;
    Ok(())
}

/// Removes a playlist from your library (for your own playlists this is "delete").
pub async fn rootlist_remove(core: &Core, playlist_id: &str) -> Result<()> {
    let bytes = core.get_protobuf(&format!("{}?decorate=revision&from=0&length=1000", rootlist_base(core))).await?;
    let list = pl4::SelectedListContent::parse_from_bytes(&bytes)?;
    let items = &list.contents.get_or_default().items;
    let (index, uri) = items
        .iter()
        .enumerate()
        .find(|(_, it)| playlist_id_from(it.uri()) == Some(playlist_id))
        .map(|(i, it)| (i, it.uri().to_string()))
        .ok_or_else(|| anyhow!("{}", crate::i18n::tr("playlisty nie ma w bibliotece").to_string()))?;
    let mut o = op(pl4::op::Kind::REM);
    o.rem = protobuf::MessageField::some(pl4::Rem {
        from_index: Some(index as i32),
        length: Some(1),
        items: vec![item(&uri)],
        ..Default::default()
    });
    apply_ops(core, &rootlist_base(core), vec![o]).await?;
    invalidate_library().await;
    Ok(())
}

/// Creates a new playlist owned by you and puts it at the top of your library. Returns its id.
pub async fn playlist_create(core: &Core, name: &str) -> Result<String> {
    let req = pl4::ListUpdateRequest {
        attributes: protobuf::MessageField::some(pl4::ListAttributes { name: Some(name.to_string()), ..Default::default() }),
        info: protobuf::MessageField::some(pl4::ChangeInfo {
            user: Some(core.username().to_string()),
            timestamp: Some(now_ms()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let reply = core.post_protobuf("/playlist/v2/playlist", req.write_to_bytes()?).await?;
    let reply = pl4::CreateListReply::parse_from_bytes(&reply)?;
    let uri = reply.uri().to_string();
    let id = playlist_id_from(&uri).ok_or_else(|| anyhow!("{}", crate::i18n::tr("nieoczekiwana odpowiedź przy tworzeniu playlisty").to_string()))?.to_string();
    rootlist_add(core, &uri).await?;
    Ok(id)
}

// ------------------------------------------------------------------ related artists / friends

/// "Fans also like": Spotify no longer ships related artists in metadata, so derive them from the
/// radio mix of the artist's most popular track (the other artists Spotify mixes in).
pub async fn related_artists(core: &Core, artist_id: &str, top: &[Track]) -> Vec<Card> {
    let Some(seed) = top.first() else { return Vec::new() };
    let Ok(mix) = radio(core, seed).await else { return Vec::new() };
    let mut seen: Vec<String> = Vec::new();
    for t in &mix {
        if let Some(a) = &t.artist_id {
            let uri = format!("spotify:artist:{a}");
            if &**a != artist_id && !seen.contains(&uri) {
                seen.push(uri);
            }
        }
        if seen.len() >= 12 {
            break;
        }
    }
    artists(core, &seen).await.unwrap_or_default()
}

/// What your friends are listening to (same service as the official right-hand panel).
pub async fn friend_activity(core: &Core) -> Result<Vec<FriendActivity>> {
    let v = core.get_json("/presence-view/v1/buddylist").await?;
    let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    Ok(v
        .get("friends")
        .and_then(|f| f.as_array())
        .map(|arr| {
            arr.iter()
                .map(|f| {
                    let user = f.get("user").cloned().unwrap_or_default();
                    let track = f.get("track").cloned().unwrap_or_default();
                    let artist = track.get("artist").cloned().unwrap_or_default();
                    let ctx = track.get("context").cloned().unwrap_or_default();
                    FriendActivity {
                        name: s(&user, "name").into(),
                        image: Some(s(&user, "imageUrl")).filter(|u| !u.is_empty()).map(Into::into),
                        track_uri: s(&track, "uri").into(),
                        track_name: s(&track, "name").into(),
                        artist_name: s(&artist, "name").into(),
                        context_name: s(&ctx, "name").into(),
                        timestamp_ms: f.get("timestamp").and_then(|t| t.as_u64()).unwrap_or(0),
                    }
                })
                .collect()
        })
        .unwrap_or_default())
}
