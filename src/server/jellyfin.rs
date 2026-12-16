use anyhow::{anyhow, Result};
use futures::stream::{FuturesOrdered, StreamExt};
use futures::FutureExt;
use derive_more::with_trait::Debug;
use log::debug;
use remux_sdks::Endpoint;
use uuid::Uuid;

use super::{invalidate_cache, MediaQuery};
use crate::session::Stored;
use crate::media::{self, Catalog, CatalogId, Media, Person};
use crate::sdks::{
    self, GetItems, GetItemsQuery, ImageQuery, ItemFields, ItemFilter, ItemSortBy, JellyfinAuth,
    SortOrder,
};

/// A sign-in with Quick Connect that waits for a device that is signed in to approve its code.
#[derive(Clone, Debug, PartialEq)]
pub struct QuickConnectRequest {
    host: String,
    secret: String,
    /// The six digits to enter on the other device.
    pub code: String,
}

/// A logged in session on a Remux (or Jellyfin) server.
#[derive(Clone, Debug)]
pub struct JellyfinServer {
    pub username: String,
    /// The server's own id and name, as the session is kept with them.
    server_id: String,
    server_name: String,
    user_id: Uuid,
    #[debug(skip)]
    token: String,
    base: url::Url,
    #[debug(skip)]
    client: sdks::Api,
    /// Whether the server is a Remux one, asked of it once: it has more than a Jellyfin server.
    remux: std::sync::Arc<std::sync::OnceLock<bool>>,
    /// Whether the user may download, asked once (`can_download`).
    can_download: std::sync::Arc<std::sync::OnceLock<bool>>,
}

impl PartialEq for JellyfinServer {
    fn eq(&self, other: &Self) -> bool {
        self.base == other.base && self.user_id == other.user_id
    }
}

fn client(host: &str, token: Option<&str>) -> Result<sdks::Api> {
    let app = crate::app_host::app_host();
    client_as(host, token, &app.device_name, &app.device_id)
}

/// A client that tells the server it is another device. The server goes by the token, not by
/// the id in the header, so this goes with a token that was made for that device.
fn client_as(
    host: &str,
    token: Option<&str>,
    device: &str,
    device_id: &str,
) -> Result<sdks::Api> {
    let auth = JellyfinAuth {
        client: "Remux".to_string(),
        device: device.to_string(),
        device_id: device_id.to_string(),
        version: crate::app_host::app_host().remux_version.clone(),
        token: token.map(str::to_string),
    };
    Ok(sdks::Api::new(host, auth)?)
}

/// Text for in a header: visible ASCII, without the quotes the header is made of.
fn header_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_graphic() || c == ' ' { c } else { '?' })
        .map(|c| if c == '"' { '\'' } else { c })
        .collect()
}

/// One title in the watch history (`GET /remux/users/{id}/history`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WatchHistoryItem {
    pub id: Uuid,
    pub title: String,
    /// `Movie`, `Episode`, `Audio`, …, as the server names the kind.
    pub kind: String,
    pub series_id: Option<Uuid>,
    pub series_name: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub year: Option<i32>,
    pub runtime_seconds: Option<i64>,
    pub playback_position_seconds: i64,
    pub progress_percent: f32,
    pub play_count: i32,
    pub completed: bool,
    pub favorite: bool,
    /// An ISO 8601 date and time.
    pub last_played_at: Option<String>,
}

/// A page of the watch history, and how many titles it has in all.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WatchHistoryResponse {
    pub total_count: i64,
    #[serde(default)]
    pub items: Vec<WatchHistoryItem>,
}

/// What was watched of one genre.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GenreStat {
    pub name: String,
    pub count: u64,
    pub watch_seconds: u64,
}

/// What was watched of one show.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ShowStat {
    pub id: Uuid,
    pub title: String,
    pub episodes_watched: u64,
    pub watch_seconds: u64,
}

/// What was watched on one day.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct DailyActivity {
    /// `YYYY-MM-DD`.
    pub date: String,
    pub items_count: u64,
    pub watch_minutes: u64,
}

/// The viewing statistics of the user (`GET /remux/users/{id}/stats`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ViewingStats {
    pub total_watch_seconds: u64,
    pub movies_watched: u64,
    pub episodes_watched: u64,
    pub tracks_played: u64,
    pub total_plays: u64,
    pub in_progress_count: u64,
    pub favorites_count: u64,
    pub current_streak_days: u32,
    pub longest_streak_days: u32,
    #[serde(default)]
    pub top_genres: Vec<GenreStat>,
    #[serde(default)]
    pub most_watched_shows: Vec<ShowStat>,
    #[serde(default)]
    pub activity_by_day: Vec<DailyActivity>,
}

/// A title the server recommends, and why.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RecommendedItem {
    pub id: Uuid,
    pub title: String,
    pub kind: String,
    pub year: Option<i32>,
    pub rating: Option<f64>,
    #[serde(default)]
    pub genres: Vec<String>,
    pub match_reason: String,
    pub score: f64,
    /// Whether the server has the title ready to play now.
    #[serde(default)]
    pub ready_to_play: bool,
}

/// One row of personalised recommendations, such as "Top Picks for You" or "Hidden Gems".
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RecommendationShelf {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    #[serde(default)]
    pub items: Vec<RecommendedItem>,
}

/// The shelves (`GET /remux/users/{id}/recommendations/shelves`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RecommendationShelvesResponse {
    #[serde(default)]
    pub shelves: Vec<RecommendationShelf>,
}

/// The recommendations (`GET /remux/users/{id}/recommendations`), with what they come from.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RecommendationsResponse {
    pub reason: String,
    #[serde(default)]
    pub top_genres: Vec<String>,
    #[serde(default)]
    pub items: Vec<RecommendedItem>,
}

/// A time watched as a person says it: `0m`, `42m`, `3h 15m`; from a hundred hours on the hours
/// only (`124h`), as minutes no longer say anything there.
pub fn format_watch_duration(seconds: u64) -> String {
    let minutes = seconds / 60;
    let (hours, minutes) = (minutes / 60, minutes % 60);
    match (hours, minutes) {
        (0, minutes) => format!("{minutes}m"),
        (hours, _) if hours >= 100 => format!("{hours}h"),
        (hours, 0) => format!("{hours}h"),
        (hours, minutes) => format!("{hours}h {minutes}m"),
    }
}

/// Whether the server has no such page (a plain Jellyfin server, or a Remux one without it), as
/// against one that failed: the first is told as unavailable, the second as an error.
pub fn is_unsupported(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<sdks::ApiError>(),
        Some(sdks::ApiError::Http { status: 401 | 403 | 404 | 405, .. }) | Some(sdks::ApiError::Unauthorized)
    )
}

/// `GET /remux/users/{id}/history`.
#[derive(Clone)]
struct GetWatchHistory {
    user_id: Uuid,
    limit: u32,
    offset: u32,
}

impl Endpoint for GetWatchHistory {
    type Output = WatchHistoryResponse;

    fn path(&self) -> String {
        format!("/remux/users/{}/history", self.user_id)
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        #[derive(serde::Serialize)]
        struct Query {
            limit: u32,
            offset: u32,
        }
        Query { limit: self.limit, offset: self.offset }
    }
}

/// `GET /remux/users/{id}/stats`.
#[derive(Clone)]
struct GetViewingStats {
    user_id: Uuid,
    days: u32,
}

impl Endpoint for GetViewingStats {
    type Output = ViewingStats;

    fn path(&self) -> String {
        format!("/remux/users/{}/stats", self.user_id)
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        #[derive(serde::Serialize)]
        struct Query {
            days: u32,
        }
        Query { days: self.days }
    }
}

/// `GET /remux/users/{id}/recommendations`.
#[derive(Clone)]
struct GetRecommendations {
    user_id: Uuid,
    limit: u32,
    /// A mood to narrow them to (`cozy`, `mind-bending`...).
    mood: Option<String>,
}

impl Endpoint for GetRecommendations {
    type Output = RecommendationsResponse;

    fn path(&self) -> String {
        format!("/remux/users/{}/recommendations", self.user_id)
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        #[derive(serde::Serialize)]
        struct Query<'a> {
            limit: u32,
            #[serde(skip_serializing_if = "Option::is_none")]
            mood: Option<&'a str>,
        }
        Query { limit: self.limit, mood: self.mood.as_deref() }
    }
}

/// `GET /remux/users/{id}/recommendations/shelves`.
#[derive(Clone)]
struct GetRecommendationShelves {
    user_id: Uuid,
}

impl Endpoint for GetRecommendationShelves {
    type Output = RecommendationShelvesResponse;

    fn path(&self) -> String {
        format!("/remux/users/{}/recommendations/shelves", self.user_id)
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    #[test]
    fn duration_reads_as_a_person_says_it() {
        assert_eq!(format_watch_duration(0), "0m");
        assert_eq!(format_watch_duration(59), "0m");
        assert_eq!(format_watch_duration(42 * 60), "42m");
        assert_eq!(format_watch_duration(3600), "1h");
        assert_eq!(format_watch_duration(3 * 3600 + 15 * 60), "3h 15m");
        assert_eq!(format_watch_duration(124 * 3600), "124h");
        assert_eq!(format_watch_duration(124 * 3600 + 30 * 60), "124h");
    }

    #[test]
    fn history_page_reads_with_and_without_optional_fields() {
        let json = r#"{"TotalCount":2,"Items":[
            {"Id":"11111111-1111-1111-1111-111111111111","Title":"Pilot","Kind":"Episode",
             "SeriesId":"22222222-2222-2222-2222-222222222222","SeriesName":"Show","SeasonNumber":1,
             "EpisodeNumber":2,"Year":2020,"RuntimeSeconds":2700,"PlaybackPositionSeconds":900,
             "ProgressPercent":33.3,"PlayCount":1,"Completed":false,"Favorite":true,
             "LastPlayedAt":"2026-12-01T20:15:00Z"},
            {"Id":"33333333-3333-3333-3333-333333333333","Title":"Film","Kind":"Movie",
             "PlaybackPositionSeconds":0,"ProgressPercent":100.0,"PlayCount":3,"Completed":true,
             "Favorite":false}]}"#;
        let page: WatchHistoryResponse = serde_json::from_str(json).unwrap();
        assert_eq!(page.total_count, 2);
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].season_number, Some(1));
        assert_eq!(page.items[0].episode_number, Some(2));
        assert!(page.items[0].favorite);
        assert_eq!(page.items[1].series_id, None);
        assert_eq!(page.items[1].last_played_at, None);
        assert!(page.items[1].completed);
    }

    #[test]
    fn stats_read_and_lists_may_be_missing() {
        let json = r#"{"TotalWatchSeconds":7200,"MoviesWatched":3,"EpisodesWatched":10,"TracksPlayed":0,
            "TotalPlays":14,"InProgressCount":2,"FavoritesCount":5,"CurrentStreakDays":4,"LongestStreakDays":9,
            "TopGenres":[{"Name":"Drama","Count":6,"WatchSeconds":3600}],
            "MostWatchedShows":[{"Id":"22222222-2222-2222-2222-222222222222","Title":"Show","EpisodesWatched":8,"WatchSeconds":21600}],
            "ActivityByDay":[{"Date":"2026-12-01","ItemsCount":2,"WatchMinutes":95}]}"#;
        let stats: ViewingStats = serde_json::from_str(json).unwrap();
        assert_eq!(stats.current_streak_days, 4);
        assert_eq!(stats.longest_streak_days, 9);
        assert_eq!(stats.top_genres[0].name, "Drama");
        assert_eq!(stats.most_watched_shows[0].episodes_watched, 8);
        assert_eq!(stats.activity_by_day[0].watch_minutes, 95);

        let bare = r#"{"TotalWatchSeconds":0,"MoviesWatched":0,"EpisodesWatched":0,"TracksPlayed":0,
            "TotalPlays":0,"InProgressCount":0,"FavoritesCount":0,"CurrentStreakDays":0,"LongestStreakDays":0}"#;
        let stats: ViewingStats = serde_json::from_str(bare).unwrap();
        assert!(stats.top_genres.is_empty() && stats.most_watched_shows.is_empty() && stats.activity_by_day.is_empty());
    }

    #[test]
    fn recommendations_read() {
        let json = r#"{"Reason":"Because you watch Drama","TopGenres":["Drama"],"Items":[
            {"Id":"44444444-4444-4444-4444-444444444444","Title":"Next","Kind":"Movie","Year":2019,
             "Rating":7.8,"Genres":["Drama"],"MatchReason":"Drama","Score":0.92}]}"#;
        let recommendations: RecommendationsResponse = serde_json::from_str(json).unwrap();
        assert_eq!(recommendations.reason, "Because you watch Drama");
        assert_eq!(recommendations.items[0].rating, Some(7.8));
        assert_eq!(recommendations.items[0].genres, vec!["Drama".to_string()]);
        // A server that does not say it leaves it false.
        assert!(!recommendations.items[0].ready_to_play);
    }

    #[test]
    fn ready_to_play_reads_when_given() {
        let json = r#"{"Id":"44444444-4444-4444-4444-444444444444","Title":"Next","Kind":"Movie",
            "MatchReason":"Drama","Score":0.5,"ReadyToPlay":true}"#;
        let item: RecommendedItem = serde_json::from_str(json).unwrap();
        assert!(item.ready_to_play);
    }

    #[test]
    fn shelves_read_and_lists_may_be_missing() {
        let json = r#"{"Shelves":[
            {"Key":"top-picks","Title":"Top Picks for You","Subtitle":"By what you watch","Items":[
              {"Id":"44444444-4444-4444-4444-444444444444","Title":"Next","Kind":"Movie",
               "MatchReason":"Drama","Score":0.9,"ReadyToPlay":true}]},
            {"Key":"hidden-gems","Title":"Hidden Gems","Subtitle":"Little seen"}]}"#;
        let shelves: RecommendationShelvesResponse = serde_json::from_str(json).unwrap();
        assert_eq!(shelves.shelves.len(), 2);
        assert_eq!(shelves.shelves[0].title, "Top Picks for You");
        assert!(shelves.shelves[0].items[0].ready_to_play);
        assert!(shelves.shelves[1].items.is_empty());
        let bare: RecommendationShelvesResponse = serde_json::from_str("{}").unwrap();
        assert!(bare.shelves.is_empty());
    }
}

/// A streaming watch provider returned by Remux (`GET /remux/watch-providers`) or derived from
/// `provider:<Name>` item tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchProvider {
    pub id: i64,
    pub name: String,
    pub logo_path: Option<String>,
    pub color: Option<String>,
}

/// Formats a provider display name as the Remux `media_tags` tag used by `GetItemsQuery.tags`.
pub fn provider_tag(name: &str) -> String {
    format!("provider:{}", name.trim())
}

/// Combines `/remux/watch-providers` metadata with library `provider:*` tags from `/Items/Filters2`
/// so Discover prioritizes streaming services actually present in the library and degrades
/// gracefully for non-admin sessions or non-Remux servers.
pub fn merge_watch_providers(
    api_items: Vec<sdks::WatchProviderItem>,
    filter_tags: Vec<String>,
) -> Vec<WatchProvider> {
    const MAX_FALLBACK_PROVIDERS: usize = 24;
    let mut library_names: Vec<String> = Vec::new();
    let mut library_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    for tag in filter_tags {
        if let Some(rest) = tag
            .get(..9)
            .filter(|prefix| prefix.eq_ignore_ascii_case("provider:"))
            .map(|_| &tag[9..])
        {
            let trimmed = rest.trim();
            if !trimmed.is_empty() && library_keys.insert(trimmed.to_ascii_lowercase()) {
                library_names.push(trimmed.to_owned());
            }
        }
    }

    if !api_items.is_empty() && !library_names.is_empty() {
        let mut matched = Vec::new();
        let mut matched_keys = std::collections::HashSet::new();
        for item in api_items {
            let key = item.provider_name.trim().to_ascii_lowercase();
            if library_keys.contains(&key) && matched_keys.insert(key) {
                matched.push(WatchProvider {
                    id: item.provider_id,
                    name: item.provider_name,
                    logo_path: item.logo_path,
                    color: item.color,
                });
            }
        }
        for name in library_names {
            if matched_keys.insert(name.to_ascii_lowercase()) {
                matched.push(WatchProvider {
                    id: 0,
                    name,
                    logo_path: None,
                    color: None,
                });
            }
        }
        return matched;
    }

    if !api_items.is_empty() {
        return api_items
            .into_iter()
            .take(MAX_FALLBACK_PROVIDERS)
            .map(|item| WatchProvider {
                id: item.provider_id,
                name: item.provider_name,
                logo_path: item.logo_path,
                color: item.color,
            })
            .collect();
    }

    library_names
        .into_iter()
        .map(|name| WatchProvider {
            id: 0,
            name,
            logo_path: None,
            color: None,
        })
        .collect()
}

/// Whether the request never got an answer from the server (as opposed to being refused).
fn is_unreachable(err: &anyhow::Error) -> bool {
    matches!(err.downcast_ref::<sdks::ApiError>(), Some(sdks::ApiError::Unreachable(_)))
}

impl JellyfinServer {
    /// Logs in. A host without a scheme is tried over https first, then over http when the
    /// server could not be reached; a wrong password or other server error is final.
    pub async fn from_credentials(host: &str, username: &str, password: &str) -> Result<Self> {
        let host = host.trim();
        if host.contains("://") {
            return Self::log_in(host, username, password).await;
        }

        match Self::log_in(&format!("https://{host}"), username, password).await {
            Err(err) if is_unreachable(&err) => {
                debug!("{host} is not reachable over https, trying http");
                Self::log_in(&format!("http://{host}"), username, password).await
            }
            result => result,
        }
    }

    async fn log_in(host: &str, username: &str, password: &str) -> Result<Self> {
        debug!("Connecting to {host}");
        let res = client(host, None)?
            .execute(sdks::AuthenticateUserByName {
                username: Some(username.to_string()),
                pw: Some(password.to_string()),
            })
            .await?;
        Self::from_authentication(host, res, username).await
    }

    /// The session the server made: its token, the user, and what the server calls itself.
    async fn from_authentication(host: &str, res: sdks::AuthenticationResult, username: &str) -> Result<Self> {
        let token = res
            .access_token
            .ok_or_else(|| anyhow!("Missing access token"))?;
        let user = res.user.ok_or_else(|| anyhow!("Missing user"))?;
        // What the server calls itself, for the session that is kept.
        let name = sdks::public_info(host)
            .await
            .and_then(|info| info["ServerName"].as_str().map(str::to_string))
        .unwrap_or_else(|| host.to_string());

        let username = if username.is_empty() { user.name.as_str() } else { username };
        Self::new(host, username, token, user.id, res.server_id, name)
    }

    /// Asks the server for a code, which a device that is signed in approves (in its settings).
    /// A host without a scheme is tried over https first, then over http, as for a login.
    pub async fn start_quick_connect(host: &str) -> Result<QuickConnectRequest> {
        let host = host.trim();
        let host = if host.contains("://") {
            host.to_string()
        } else if sdks::public_info(&format!("https://{host}")).await.is_some() {
            format!("https://{host}")
        } else {
            format!("http://{host}")
        };
        let client = client(&host, None)?;
        if !client.execute(sdks::QuickConnectEnabled).await.unwrap_or(false) {
            return Err(anyhow!("Quick Connect is not turned on for this server."));
        }
        let started = client.execute(sdks::InitiateQuickConnect).await?;
        Ok(QuickConnectRequest { host, secret: started.secret, code: started.code })
    }

    /// The session, once the code of `request` has been approved; `None` while it has not.
    pub async fn finish_quick_connect(request: &QuickConnectRequest) -> Result<Option<Self>> {
        let client = client(&request.host, None)?;
        let state = client.execute(sdks::GetQuickConnect { secret: request.secret.clone() }).await?;
        if !state.authenticated {
            return Ok(None);
        }
        let res = client.execute(sdks::SignInWithQuickConnect { secret: request.secret.clone() }).await?;
        Self::from_authentication(&request.host, res, "").await.map(Some)
    }

    pub fn from_stored(stored: Stored) -> Result<Self> {
        Self::new(&stored.address, &stored.username, stored.token, stored.user_id, stored.server_id, stored.name)
    }

    fn new(host: &str, username: &str, token: String, user_id: Uuid, server_id: String, server_name: String) -> Result<Self> {
        Ok(Self {
            username: username.to_string(),
            server_id,
            server_name,
            user_id,
            base: url::Url::parse(&format!("{}/", host.trim_end_matches('/')))?,
            client: client(host, Some(&token))?,
            token,
            remux: Default::default(),
            can_download: Default::default(),
        })
    }

    /// Signs in to an account that was kept, if its token is still good. `None` when the server
    /// no longer knows it: the account is taken out of the list then.
    pub async fn resume(stored: Stored) -> Result<Option<Self>> {
        let server = Self::from_stored(stored)?;
        match server.current_user().await? {
            Some(name) => Ok(Some(server.with_username(name))),
            None => {
                crate::session::forget(&server.to_stored());
                Ok(None)
            }
        }
    }

    /// Takes a kept account away: its token is ended at the server (if that can be reached) and
    /// it is not offered any more.
    pub async fn remove_account(stored: Stored) {
        if let Ok(server) = Self::from_stored(stored.clone()) {
            server.log_out().await;
        }
        crate::session::forget(&stored);
    }

    pub fn to_stored(&self) -> Stored {
        Stored {
            server_id: self.server_id.clone(),
            name: self.server_name.clone(),
            address: self.address(),
            token: self.token.clone(),
            user_id: self.user_id,
            username: self.username.clone(),
        }
    }

    /// Where the server is.
    pub fn address(&self) -> String {
        self.base.as_str().trim_end_matches('/').to_string()
    }

    /// The same session, now that the name of the user is known.
    pub fn with_username(&self, username: String) -> Self {
        Self { username, ..self.clone() }
    }

    /// Asks the server who the token is of: the name of the user, or that the token is not good
    /// any more (`None`), as opposed to the server not answering (an error).
    pub async fn current_user(&self) -> Result<Option<String>> {
        match self.client.execute(sdks::GetCurrentUser).await {
            Ok(user) => Ok(Some(user.name)),
            Err(sdks::ApiError::Unauthorized) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// The user's settings on the server (subtitles, audio, the language of the titles), and
    /// whether the user is an administrator of it.
    pub async fn me(&self) -> Result<(sdks::UserConfiguration, bool)> {
        let user = self.client.execute(sdks::GetCurrentUser).await?;
        Ok((user.configuration.unwrap_or_default(), user.policy.is_administrator))
    }

    /// Saves the user's settings: all of them, as the server keeps what is sent.
    pub async fn save_user_configuration(&self, config: sdks::UserConfiguration) -> Result<()> {
        self.client
            .execute(sdks::UpdateUserConfiguration { user_id: self.user_id, config })
            .await?;
        // Titles and their streams come back as the new settings make them.
        invalidate_cache();
        Ok(())
    }

    /// The languages the server knows (what its own web client offers to pick from).
    pub async fn cultures(&self) -> Result<Vec<sdks::CultureDto>> {
        Ok(self.client.execute(sdks::GetCultures).await?)
    }

    pub fn user_id(&self) -> Uuid {
        self.user_id
    }

    /// Whether this is a Remux server and not a plain Jellyfin one: its public info (which needs
    /// no login) names a Remux version. Asked once. A server that can't be asked counts as
    /// Jellyfin, which is the safe side: it is not shown what only a Remux server has.
    pub async fn is_remux(&self) -> bool {
        if let Some(known) = self.remux.get() {
            return *known;
        }
        let answer = async {
            let info = sdks::public_info(self.base.as_str()).await?;
            Some(info.get("RemuxVersion").is_some())
        }
        .await;
        match answer {
            Some(remux) => {
                let _ = self.remux.set(remux);
                remux
            }
            None => false,
        }
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    /// Tells the server what this device can play, ahead of the first playback: it keeps the
    /// profile on the device, to sort the versions of a title by.
    pub async fn report_device_profile(&self, device_profile: crate::sdks::DeviceProfile) -> Result<()> {
        self.client
            .execute(crate::sdks::PostFullCapabilities { device_profile })
            .await?;
        Ok(())
    }

    /// The server as another device of this user. The server keeps what a device plays with
    /// (the device profile, by which it sorts the versions of a title) on the device, and goes
    /// by the token to know which it is: so a Chromecast gets a session of its own, which does not
    /// change what this device is shown. `saved` is the token of an earlier one.
    ///
    /// The session is made with Quick Connect, which this session approves itself, so the
    /// viewer has nothing to do. A server with Quick Connect off is an error here.
    pub async fn session_for_device(
        &self,
        device_id: &str,
        device_name: &str,
        saved: Option<String>,
    ) -> Result<Self> {
        let host = self.base.as_str().trim_end_matches('/').to_string();
        let (device_id, device_name) = (header_text(device_id), header_text(device_name));
        let with_token = |token: String| -> Result<Self> {
            Ok(Self {
                username: self.username.clone(),
                server_id: self.server_id.clone(),
                server_name: self.server_name.clone(),
                user_id: self.user_id,
                base: self.base.clone(),
                client: client_as(&host, Some(&token), &device_name, &device_id)?,
                token,
                // The same server, so the same answer.
                remux: self.remux.clone(),
                can_download: self.can_download.clone(),
            })
        };

        if let Some(token) = saved {
            let session = with_token(token)?;
            let query = GetItemsQuery { limit: Some(1), ..session.items_query() };
            if session.client.execute(GetItems(query)).await.is_ok() {
                return Ok(session);
            }
            debug!("the saved session of {device_name} is no longer good");
        }

        // A session of that device: Quick Connect, started as it, approved by this session.
        let device = client_as(&host, None, &device_name, &device_id)?;
        let initiated = device.execute(sdks::InitiateQuickConnect).await?;
        self.authorize_quick_connect(&initiated.code).await?;
        let signed_in = device.execute(sdks::SignInWithQuickConnect { secret: initiated.secret }).await?;
        let token = signed_in
            .access_token
            .ok_or_else(|| anyhow!("Quick Connect gave no token"))?;
        with_token(token.to_string())
    }

    /// URL of an image of `media`, or `None` when it has none of that type.
    pub fn image_url(&self, media: &Media, image_type: media::ImageType) -> Option<String> {
        // PERFORMANCE: no larger than it is shown (with the pixels of a phone's screen, ~3 per
        // point, and a 4K TV for the backdrop): an original is decoded, and kept, in full.
        let max_width = match image_type {
            media::ImageType::Poster => 500,
            media::ImageType::Thumb | media::ImageType::Logo => 800,
            _ => 1920,
        };
        self.image_url_at(media, image_type, max_width)
    }

    /// As [`Self::image_url`], at most `max_width` pixels wide: for a picture that is shown larger
    /// than its kind usually is (a poster as the whole hero of a phone).
    pub fn image_url_at(&self, media: &Media, image_type: media::ImageType, max_width: u32) -> Option<String> {
        let kind = match image_type {
            media::ImageType::Poster => sdks::ImageType::Primary,
            media::ImageType::Backdrop => sdks::ImageType::Backdrop,
            media::ImageType::Logo => sdks::ImageType::Logo,
            media::ImageType::Thumb => sdks::ImageType::Thumb,
            // Jellyfin has no textless posters.
            media::ImageType::PosterTextless => return None,
        };
        // The picture of an episode is a still, wide: as a poster it shows its season's or its show's.
        let episode_poster = image_type == media::ImageType::Poster
            && media.media_type == media::MediaType::Episode
            && (media.images.parent_poster.is_some() || media.images.series_poster.is_some());
        // An episode or season without its own picture shows its season's or its show's.
        let owner = if media.images.tag(image_type).is_some() && !episode_poster {
            media.id
        } else {
            match image_type {
                media::ImageType::Thumb => media.images.parent_thumb?,
                media::ImageType::Backdrop => media.images.parent_backdrop?,
                media::ImageType::Poster => media.images.parent_poster.or(media.images.series_poster)?,
                _ => return None,
            }
        };
        let query = ImageQuery { max_width: Some(max_width), ..Default::default() };
        Some(sdks::item_image_url(&self.base, owner, kind, &query).to_string())
    }

    /// The cover of an album, by its id: what a track shows when it has no picture of its own.
    pub fn cover_url(&self, album: Uuid, width: u32) -> String {
        sdks::item_image_url(
            &self.base,
            album,
            sdks::ImageType::Primary,
            &ImageQuery {
                max_width: Some(width),
                ..Default::default()
            },
        )
        .to_string()
    }

    /// The portrait on the page of a person, `None` when there is none.
    pub fn portrait_url(&self, person: &Media) -> Option<String> {
        person.images.poster.as_ref()?;
        Some(
            sdks::item_image_url(
                &self.base,
                person.id,
                sdks::ImageType::Primary,
                &ImageQuery {
                    max_width: Some(480),
                    ..Default::default()
                },
            )
            .to_string(),
        )
    }

    /// A portrait of a cast or crew member, `None` when there is none.
    /// The still of an episode, its own picture (its `Primary`), `max_width` wide: what an
    /// episode's card shows on its show's page. `None` when it has none.
    pub fn still_url(&self, episode: &Media, max_width: u32) -> Option<String> {
        episode.images.poster.as_ref()?;
        let query = ImageQuery { max_width: Some(max_width), ..Default::default() };
        Some(sdks::item_image_url(&self.base, episode.id, sdks::ImageType::Primary, &query).to_string())
    }

    pub fn person_image_url(&self, person: &Person) -> Option<String> {
        person.has_image.then(|| {
            sdks::item_image_url(
                &self.base,
                person.id,
                sdks::ImageType::Primary,
                &ImageQuery {
                    max_width: Some(240),
                    ..Default::default()
                },
            )
            .to_string()
        })
    }

    pub async fn set_watched(&self, watched: bool, media: &Media) -> Result<()> {
        self.client
            .execute(sdks::TogglePlayed {
                user_id: self.user_id,
                item_id: media.id,
                played: watched,
            })
            .await?;
        crate::user_data::changed([Some(media.id), media.series_id, media.season_id]);
        if watched {
            crate::downloads::cleanup_watched_download(media.id, self.user_id);
        }
        Ok(())
    }

    pub async fn set_watchlist(&self, watchlist: bool, media: &Media) -> Result<()> {
        self.client
            .execute(sdks::ToggleWatchlist {
                user_id: self.user_id,
                item_id: media.id,
                watchlist,
            })
            .await?;
        crate::user_data::changed([Some(media.id), media.series_id, media.season_id]);
        Ok(())
    }

    pub async fn set_ignored(&self, ignored: bool, item: &Media) -> Result<()> {
        self.client
            .execute(sdks::ToggleIgnored {
                user_id: self.user_id,
                item_id: item.id,
                ignored,
            })
            .await?;
        crate::user_data::changed([Some(item.id), item.series_id, item.season_id]);
        Ok(())
    }

    pub async fn set_favorite(&self, favorite: bool, media: &Media) -> Result<()> {
        self.client
            .execute(sdks::ToggleFavorite {
                user_id: self.user_id,
                item_id: media.id,
                favorite,
            })
            .await?;
        crate::user_data::changed([Some(media.id), media.series_id, media.season_id]);
        Ok(())
    }

    /// The playlists of this user, by name.
    pub async fn playlists(&self) -> Result<Vec<(Uuid, String)>> {
        let found = self
            .client
            .execute(GetItems(GetItemsQuery {
                include_item_types: Some(vec![sdks::MediaType::Playlist]),
                sort_by: Some(vec![ItemSortBy::SortName]),
                limit: None,
                ..self.items_query()
            }))
            .await?;
        Ok(found.items.into_iter().map(|item| (item.id, item.name.unwrap_or_default())).collect())
    }

    /// The playlists of this user, by name, with how many items each has.
    pub async fn playlists_with_counts(&self) -> Result<Vec<(Uuid, String, i64)>> {
        let found = self
            .client
            .execute(GetItems(GetItemsQuery {
                include_item_types: Some(vec![sdks::MediaType::Playlist]),
                sort_by: Some(vec![ItemSortBy::SortName]),
                limit: None,
                fields: Some(vec![ItemFields::ChildCount, ItemFields::ItemCounts]),
                ..self.items_query()
            }))
            .await?;
        let counted = found.items.into_iter().map(|item| async move {
            let count = match item.child_count {
                Some(count) => count,
                // A server that does not say: its list is asked for, and that has the total.
                None => self
                    .client
                    .execute(sdks::GetPlaylistItems { playlist_id: item.id, user_id: self.user_id, start_index: 0, limit: 1 })
                    .await
                    .map(|list| list.total_record_count)
                    .unwrap_or(0),
            };
            (item.id, item.name.unwrap_or_default(), count)
        });
        Ok(futures::future::join_all(counted).await)
    }

    pub async fn add_to_playlist(&self, playlist: Uuid, media: &Media) -> Result<()> {
        self.client
            .execute(sdks::AddToPlaylist { playlist_id: playlist, user_id: self.user_id, item_id: media.id })
            .await?;
        invalidate_cache();
        Ok(())
    }

    /// Takes an item out of a playlist, by the entry it has there (`Media::playlist_item_id`).
    pub async fn remove_from_playlist(&self, playlist: Uuid, entry: &str) -> Result<()> {
        self.client
            .execute(sdks::RemoveFromPlaylist { playlist_id: playlist, entry_id: entry.to_string() })
            .await?;
        invalidate_cache();
        Ok(())
    }

    pub async fn create_playlist(&self, name: &str, media: &Media) -> Result<()> {
        self.client
            .execute(sdks::CreatePlaylist { name: name.to_string(), user_id: self.user_id, item_id: media.id })
            .await?;
        invalidate_cache();
        Ok(())
    }

    /// Lets the device that shows `code` sign in as this user.
    pub async fn authorize_quick_connect(&self, code: &str) -> Result<()> {
        let approved = self
            .client
            .execute(sdks::AuthorizeQuickConnect { code: code.to_string() })
            .await?;
        if approved {
            Ok(())
        } else {
            Err(anyhow!("The code was not accepted"))
        }
    }

    /// Changes the password. The server then ends every session of the user, this one too.
    pub async fn change_password(&self, current: &str, new: &str) -> Result<()> {
        self.client
            .execute(sdks::ChangePassword {
                user_id: self.user_id,
                current_pw: current.to_string(),
                new_pw: new.to_string(),
            })
            .await?;
        Ok(())
    }

    /// Sends a log to the server. Gives the name it is kept under there.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub async fn upload_log(&self, text: String) -> Result<String> {
        let answer = self.client.execute(sdks::ClientLogDocument { text }).await?;
        Ok(answer
            .get("FileName")
            .and_then(|name| name.as_str())
            .unwrap_or_default()
            .to_string())
    }

    pub fn api(&self) -> &sdks::Api {
        &self.client
    }

    /// An address on the server, relative to its base: for a transcode the server named.
    pub fn url_for(&self, path: &str) -> Result<url::Url> {
        Ok(self.base.join(path.trim_start_matches('/'))?)
    }

    /// The original file. A media element can follow the server's redirect to wherever the
    /// file lives, but only when it is handed this address as it is, not through `fetch`.
    pub fn direct_stream_url(&self, item_id: Uuid, source_id: Uuid) -> url::Url {
        sdks::video_stream_url(
            &self.base,
            item_id,
            &sdks::VideoStreamQuery {
                static_: Some(true),
                media_source_id: Some(source_id),
                ..Default::default()
            },
            Some(&self.token),
        )
    }

    /// A track as a media element takes it: the file as it is, with the key in the address.
    pub fn audio_url(&self, id: Uuid) -> url::Url {
        let mut url = self.base.join(&format!("audio/{id}/stream")).unwrap_or_else(|_| self.base.clone());
        url.query_pairs_mut().append_pair("Static", "true").append_pair("ApiKey", &self.token);
        url
    }

    // `queue_track` (a track for the music player) comes back with the music player (PLAN.md, step 3).

    /// The original file to save, as the server's own Download gives it (with its name): what the
    /// web's Download opens.
    pub fn download_url(&self, item_id: Uuid) -> url::Url {
        let mut url = self.base.join(&format!("Items/{item_id}/Download")).unwrap_or_else(|_| self.base.clone());
        url.query_pairs_mut().append_pair("api_key", &self.token);
        url
    }

    /// Whether the server lets the user download (the user's "Allow media downloading"), asked
    /// once for each session.
    pub async fn can_download(&self) -> bool {
        if let Some(can) = self.can_download.get() {
            return *can;
        }
        match self.client.execute(sdks::GetCurrentUser).await {
            Ok(user) => {
                let can = user.policy.enable_content_downloading;
                let _ = self.can_download.set(can);
                can
            }
            Err(error) => {
                log::warn!("could not ask whether the user may download: {error}");
                false
            }
        }
    }

    /// An item as the server has it, with its versions: what a download keeps of it, to show
    /// and play it without the server (`downloads`).
    pub async fn item_dto(&self, id: Uuid) -> Result<Option<sdks::BaseItemDto>> {
        let mut query = self.items_query();
        query.ids = Some(vec![id]);
        query.fields.get_or_insert_default().push(ItemFields::MediaSources);
        let res = self.client.execute(GetItems(query)).await?;
        Ok(res.items.into_iter().next().map(playable))
    }

    /// A text subtitle as WebVTT.
    #[allow(dead_code)]
    pub fn subtitle_url(&self, item_id: Uuid, source_id: Uuid, index: i64) -> url::Url {
        self.subtitle_url_for_format(item_id, source_id, index, "vtt")
    }

    /// A text subtitle in the requested format (e.g. `"ass"` for native mpv libass, `"vtt"` elsewhere).
    pub fn subtitle_url_for_format(&self, item_id: Uuid, source_id: Uuid, index: i64, format: &str) -> url::Url {
        sdks::subtitle_url(&self.base, item_id, source_id, index, format, Some(&self.token))
    }

    pub async fn genres(&self) -> Result<Vec<media::Genre>> {
        let res = self
            .client
            .execute(sdks::GetItemsFilters(sdks::ItemsFiltersQuery {
                include_item_types: Some(vec![sdks::MediaType::Series, sdks::MediaType::Movie]),
                // without a user this is 10x slower
                user_id: Some(self.user_id),
                ..Default::default()
            }))
            .await?;

        Ok(res
            .genres
            .unwrap_or_default()
            .into_iter()
            .map(|name| media::Genre {
                id: name.clone(),
                name,
            })
            .collect())
    }

    /// Streaming watch providers from `GET /remux/watch-providers` intersected with library
    /// `provider:*` tags. Returns an empty list gracefully on Jellyfin or 404/403 responses.
    pub async fn watch_providers(&self) -> Result<Vec<WatchProvider>> {
        let api_items = match self.client.execute(sdks::GetWatchProviders).await {
            Ok(items) => items,
            Err(sdks::ApiError::Http { status: 401 | 403 | 404 | 405, .. })
            | Err(sdks::ApiError::Unauthorized) => Vec::new(),
            Err(error) => {
                debug!("watch_providers unavailable: {error}");
                Vec::new()
            }
        };
        let filter_tags = self
            .client
            .execute(sdks::GetItemsFilters(sdks::ItemsFiltersQuery {
                include_item_types: Some(vec![sdks::MediaType::Series, sdks::MediaType::Movie]),
                user_id: Some(self.user_id),
                ..Default::default()
            }))
            .await
            .ok()
            .and_then(|res| res.tags)
            .unwrap_or_default();
        Ok(merge_watch_providers(api_items, filter_tags))
    }

    /// The titles this user watched, the latest first (`GET /remux/users/{id}/history`). A server
    /// that is not a Remux one answers an error (`is_unsupported`).
    pub async fn get_watch_history(&self, limit: u32, offset: u32) -> Result<WatchHistoryResponse> {
        Ok(self.client.execute(GetWatchHistory { user_id: self.user_id, limit, offset }).await?)
    }

    /// What this user watched in the last `days` days, or in all with 0 (`GET
    /// /remux/users/{id}/stats`).
    pub async fn get_viewing_stats(&self, days: u32) -> Result<ViewingStats> {
        Ok(self.client.execute(GetViewingStats { user_id: self.user_id, days }).await?)
    }

    /// Titles to watch next, by what this user watched (`GET /remux/users/{id}/recommendations`).
    pub async fn get_recommendations(&self, limit: u32) -> Result<RecommendationsResponse> {
        self.get_recommendations_for_mood(limit, None).await
    }

    /// The same, narrowed to a mood such as `cozy` (`?mood=`).
    pub async fn get_recommendations_for_mood(&self, limit: u32, mood: Option<&str>) -> Result<RecommendationsResponse> {
        let mood = mood.map(str::to_owned);
        Ok(self.client.execute(GetRecommendations { user_id: self.user_id, limit, mood }).await?)
    }

    /// Several rows of recommendations (`GET /remux/users/{id}/recommendations/shelves`). A server
    /// without them answers an error (`is_unsupported`).
    pub async fn get_recommendation_shelves(&self) -> Result<RecommendationShelvesResponse> {
        Ok(self.client.execute(GetRecommendationShelves { user_id: self.user_id }).await?)
    }

    /// Hides a title from the recommendations by its id alone, or shows it again
    /// (`/remux/users/{id}/ignored/{item_id}`); `set_ignored` needs a whole `Media`.
    pub async fn set_ignored_id(&self, id: Uuid, ignored: bool) -> Result<()> {
        self.client.execute(sdks::ToggleIgnored { user_id: self.user_id, item_id: id, ignored }).await?;
        crate::user_data::changed([Some(id), None, None]);
        Ok(())
    }

    /// An item with everything its detail page shows, which lists leave out: the cast and crew
    /// can be over a hundred people.
    pub async fn media_details(&self, id: Uuid) -> Result<Option<Media>> {
        let mut query = self.items_query();
        query.ids = Some(vec![id]);
        query
            .fields
            .get_or_insert_default()
            .extend([ItemFields::People, ItemFields::RemoteTrailers, ItemFields::LocalTrailerCount]);

        let res = self
            .client
            .execute(GetItems(query))
            .await?;
        // The player loads what it plays with this, a trailer too.
        res.items.into_iter().next().map(|item| Media::try_from(playable(item))).transpose()
    }

    /// The trailers of `id` that the server has itself (files beside the title, or Remux's), to
    /// play in the player (`playable`).
    pub async fn local_trailers(&self, id: Uuid) -> Result<Vec<Media>> {
        let items = self.client.execute(GetLocalTrailers { id, user_id: self.user_id }).await?;
        Ok(items
            .into_iter()
            .filter_map(|item| Media::try_from(playable(item)).ok())
            .collect())
    }

    /// The versions of a movie or episode, with their streams. A separate request, as it is the
    /// heaviest part of an item and only needed to play it.
    pub async fn media_sources(&self, id: Uuid) -> Result<Vec<media::MediaSource>> {
        let mut query = self.items_query();
        query.ids = Some(vec![id]);
        query.fields = Some(vec![ItemFields::MediaSources]);
        let res = self.client.execute(GetItems(query)).await?;
        Ok(res
            .items
            .into_iter()
            .next()
            .map(|item| Media::try_from(playable(item)))
            .transpose()?
            .map(|item| item.media_sources)
            .unwrap_or_default())
    }

    /// What the hero of the home screen shows: what the viewer is in the middle of, then their
    /// watchlist (the last added first, on a Remux server), then favorites they have not seen yet
    /// (random), and to fill up, popular things they have not seen yet (this week's most popular).
    /// Episodes stand for their show, whose Play button plays the episode that is next.
    ///
    /// Each of the last three is asked for `count` items, which is always enough: of the ones it
    /// gives, only those already in the hero are left out, and there are at most `count - room` of
    /// those, so `room` new ones are among the first `count`.
    ///
    /// The four are asked for at once, each for all the room there is: how much of them is needed
    /// is only known when the ones before are in, and waiting for that made the hero as slow as
    /// all the requests together. They are put together in the order above, and the hero is
    /// there as soon as it is full: what is still under way then is dropped.
    async fn hero(&self, q: &MediaQuery) -> Result<Vec<Media>> {
        let count = q.limit as usize;
        let wanted = |item: &Media| {
            (q.types.is_empty() || q.types.contains(&item.media_type))
                && (q.genres.is_empty() || q.genres.iter().any(|genre| item.genres.contains(genre)))
        };

        // What is being watched, with the shows that go with it.
        let resumable = async {
            let resumable = self
                .client
                .execute(GetItems(GetItemsQuery {
                    include_item_types: Some(vec![sdks::MediaType::Movie, sdks::MediaType::Episode]),
                    filters: Some(vec![ItemFilter::IsResumable]),
                    sort_by: Some(vec![ItemSortBy::DatePlayed]),
                    sort_order: Some(vec![SortOrder::Descending]),
                    limit: Some(count as u32 * 2),
                    ..self.items_query()
                }))
                .await?;

            // In that order, one entry per movie or show.
            let mut order: Vec<Uuid> = Vec::new();
            let mut movies: Vec<Media> = Vec::new();
            for item in resumable.items {
                let item = Media::try_from(item)?;
                let id = match item.media_type {
                    media::MediaType::Episode => match item.series_id {
                        Some(series) => series,
                        None => continue,
                    },
                    _ => item.id,
                };
                if order.contains(&id) {
                    continue;
                }
                order.push(id);
                if item.id == id {
                    movies.push(item);
                }
            }

            // The shows themselves are one more request.
            let show_ids: Vec<Uuid> = order.iter().copied().filter(|id| !movies.iter().any(|m| m.id == *id)).collect();
            let mut known: Vec<Media> = movies;
            if !show_ids.is_empty() {
                let mut query = self.items_query();
                query.ids = Some(show_ids);
                let shows = self.client.execute(GetItems(query)).await?;
                for item in shows.items {
                    known.push(Media::try_from(item)?);
                }
            }
            let mut items: Vec<Media> = order
                .iter()
                .filter_map(|id| known.iter().find(|item| item.id == *id).cloned())
                .filter(|item| wanted(item))
                .collect();
            items.truncate(count);
            Ok::<_, anyhow::Error>(items.into_iter().map(Ok).collect::<Vec<Result<Media>>>())
        };

        // The watchlist, which only a Remux server has, the last added first.
        let watchlist = async {
            if !self.is_remux().await {
                return Ok(Vec::new());
            }
            let res = self
                .client
                .execute(GetItems(GetItemsQuery {
                    include_item_types: Some(q.types.iter().cloned().map(Into::into).collect()),
                    genres: (!q.genres.is_empty()).then(|| q.genres.clone()),
                    is_watchlist: Some(true),
                    sort_by: Some(vec![ItemSortBy::DateWatchlisted]),
                    sort_order: Some(vec![SortOrder::Descending]),
                    limit: Some(count as u32),
                    ..self.items_query()
                }))
                .await?;
            Ok::<_, anyhow::Error>(res.items.into_iter().map(Media::try_from).collect::<Vec<Result<Media>>>())
        };

        // Favorites that have not been watched, in a random order, for all the room that is left:
        // popular things are only to fill up what these leave.
        let favorites = async {
            let res = self
                .client
                .execute(GetItems(GetItemsQuery {
                    include_item_types: Some(q.types.iter().cloned().map(Into::into).collect()),
                    genres: (!q.genres.is_empty()).then(|| q.genres.clone()),
                    // Two filters in one request are not understood by the server.
                    is_favorite: Some(true),
                    filters: Some(vec![ItemFilter::IsUnplayed]),
                    sort_by: Some(vec![ItemSortBy::Random]),
                    limit: Some(count as u32),
                    ..self.items_query()
                }))
                .await?;
            Ok::<_, anyhow::Error>(res.items.into_iter().map(Media::try_from).collect::<Vec<Result<Media>>>())
        };

        // What is popular this week, that has not been watched.
        let popular = async {
            let res = self
                .client
                .execute(GetItems(GetItemsQuery {
                    include_item_types: Some(q.types.iter().cloned().map(Into::into).collect()),
                    genres: (!q.genres.is_empty()).then(|| q.genres.clone()),
                    filters: Some(vec![ItemFilter::IsUnplayed]),
                    // What the server's viewers watch this week.
                    sort_by: Some(vec![ItemSortBy::PopularityWeek]),
                    sort_order: Some(vec![SortOrder::Descending]),
                    limit: Some(count as u32),
                    ..self.items_query()
                }))
                .await?;
            Ok::<_, anyhow::Error>(res.items.into_iter().map(Media::try_from).collect::<Vec<Result<Media>>>())
        };

        // All four are under way; their answers are taken in the order above, and as soon as the
        // hero is full the rest is let go, so a slow one that is not needed does not hold it up.
        let mut lists = FuturesOrdered::new();
        lists.push_back(resumable.boxed_local());
        lists.push_back(watchlist.boxed_local());
        lists.push_back(favorites.boxed_local());
        lists.push_back(popular.boxed_local());

        let Some(resumable) = lists.next().await else {
            return Ok(Vec::new());
        };
        let mut items: Vec<Media> = resumable?.into_iter().collect::<Result<_>>()?;
        while items.len() < count {
            let Some(found) = lists.next().await else {
                break;
            };
            let room = count - items.len();
            let mut added = 0;
            for item in found? {
                if added >= room {
                    break;
                }
                let item = item?;
                if !items.iter().any(|existing| existing.id == item.id) {
                    items.push(item);
                    added += 1;
                }
            }
        }
        Ok(items)
    }

    pub async fn media(&self, q: &MediaQuery) -> Result<Vec<Media>> {
        if let Some(playlist) = q.playlist {
            let res = self
                .client
                .execute(sdks::GetPlaylistItems {
                    playlist_id: playlist,
                    user_id: self.user_id,
                    start_index: q.offset,
                    limit: q.limit,
                })
                .await?;
            return res.items.into_iter().map(Media::try_from).collect();
        }
        if q.catalog == Some(CatalogId::Hero) {
            // One page: it is all of it.
            return if q.offset == 0 {
                let hero = self.hero(q).await;
                if let Err(err) = &hero {
                    log::error!("hero: {err:?}");
                }
                hero
            } else {
                Ok(Vec::new())
            };
        }
        if q.catalog == Some(CatalogId::NextUp) {
            let res = self
                .client
                .execute(sdks::GetNextUp(sdks::NextUpQuery {
                    user_id: Some(self.user_id),
                    limit: Some(q.limit),
                    start_index: Some(q.offset),
                    ..Default::default()
                }))
                .await?;
            return res.items.into_iter().map(Media::try_from).collect();
        }
        if let (true, Some(CatalogId::Collection(library))) = (q.latest, &q.catalog) {
            // One page: it is all of it. What has been watched is left out, as Jellyfin does.
            if q.offset > 0 {
                return Ok(Vec::new());
            }
            let res = self
                .client
                .execute(sdks::GetItemsLatest(sdks::ItemsLatestQuery {
                    user_id: Some(self.user_id),
                    parent_id: Some(*library),
                    fields: self.items_query().fields,
                    // A mixed library has no kind of item to ask for.
                    include_item_types: (!q.types.is_empty()).then(|| q.types.iter().cloned().map(Into::into).collect()),
                    is_played: Some(false),
                    limit: Some(q.limit.max(40)),
                    ..Default::default()
                }))
                .await?;
            let items = res.into_iter().map(Media::try_from).collect::<Result<Vec<_>>>()?;
            return Ok(items
                .into_iter()
                .filter(|item| q.types.is_empty() || q.types.contains(&item.media_type))
                .collect());
        }
        let mut filters = match q.catalog {
            Some(CatalogId::Favorites) => vec![ItemFilter::IsFavorite],
            _ => vec![],
        };
        if q.hide_watched {
            filters.push(ItemFilter::IsUnplayed);
        }

        let (sort_by, sort_order) = match q.sort.filter(|_| q.search_query.is_none()) {
            Some(sort) => (
                Some(sort.item_sorts()),
                Some(vec![if q.descending { SortOrder::Descending } else { SortOrder::Ascending }]),
            ),
            None => (None, None),
        };

        let parent_id = match q.catalog {
            Some(CatalogId::Collection(id)) => Some(id),
            _ => q.parent,
        };

        let res = self
            .client
            .execute(GetItems(GetItemsQuery {
                include_item_types: Some(q.types.iter().cloned().map(Into::into).collect()),
                recursive: q.recursive,
                parent_id,
                limit: Some(q.limit),
                start_index: Some(q.offset),
                genres: (!q.genres.is_empty()).then(|| q.genres.clone()),
                tags: (!q.tags.is_empty()).then(|| q.tags.clone()),
                search_term: q.search_query.clone(),
                filters: (!filters.is_empty()).then_some(filters),
                person_ids: q.person.map(|id| vec![id.to_string()]),
                artist_ids: q.artist.map(|id| vec![id]),
                album_artist_ids: q.album_artist.map(|id| vec![id]),
                sort_by,
                sort_order,
                ..self.items_query()
            }))
            .await?;
        // An item of a kind the app has no page for (a folder, a trailer) is left out, and does
        // not take the whole list with it.
        Ok(res.items.into_iter().filter_map(|item| Media::try_from(item).ok()).collect())
    }

    /// The next episode to watch of a series.
    pub async fn nextup(&self, series: &Media) -> Result<Vec<Media>> {
        let res = self
            .client
            .execute(sdks::GetNextUp(sdks::NextUpQuery {
                user_id: Some(self.user_id),
                series_id: Some(series.id),
                limit: Some(1),
                // A half seen episode is the next one (Jellyfin's default, said outright).
                enable_resumable: Some(true),
                ..Default::default()
            }))
            .await?;
        res.items.into_iter().map(Media::try_from).collect()
    }

    /// The libraries the user can browse, in the server's order.
    pub async fn libraries(&self) -> Result<Vec<media::Library>> {
        Ok(Self::libraries_of(self.user_views().await?))
    }

    /// What the server says the user's views are: the one request that the libraries and the rows
    /// of the home screen are both made from.
    pub async fn user_views(&self) -> Result<Vec<sdks::BaseItemDto>> {
        Ok(self
            .client
            .execute(sdks::GetUserViews { user_id: self.user_id })
            .await?
            .items)
    }

    /// The libraries in `views`, in the server's order.
    pub fn libraries_of(views: Vec<sdks::BaseItemDto>) -> Vec<media::Library> {
        views
            .into_iter()
            // The playlists have a card of their own on the Media page.
            .filter(|item| item.collection_type != Some(sdks::CollectionType::Playlists))
            .filter_map(|item| {
                Some(media::Library {
                    id: item.id,
                    name: item.name?,
                    has_image: item.image_tags.is_some_and(|tags| tags.primary.is_some()),
                    live_tv: item.collection_type == Some(sdks::CollectionType::Livetv),
                })
            })
            .collect()
    }

    /// Whether the server forces its own order of the libraries on everyone, which its public info
    /// says (an older server doesn't, and then it is found out when an order is saved).
    pub async fn library_order_forced(&self) -> bool {
        let info = async {
            sdks::public_info(self.base.as_str()).await
        };
        info.await
            .and_then(|info| info.get("RemuxForceDefaultViewOrder")?.as_bool())
            .unwrap_or(false)
    }

    /// Saves the order the user wants their libraries in, and says whether the server kept to it.
    /// A server can force its own order on everyone (Remux: `ForceDefaultViewOrder`): it then
    /// accepts the order and shows another, which is how a client finds out.
    pub async fn set_library_order(&self, order: &[Uuid]) -> Result<bool> {
        let user = self.client.execute(sdks::GetCurrentUser).await?;
        let mut config = user.configuration.unwrap_or_default();
        config.ordered_views = order.iter().map(|id| id.to_string()).collect();
        self.client
            .execute(sdks::UpdateUserConfiguration { user_id: self.user_id, config })
            .await?;
        // The views come in another order now.
        invalidate_cache();
        let shown: Vec<Uuid> = self.libraries().await?.into_iter().filter(|library| !library.live_tv).map(|library| library.id).collect();
        // Libraries the user may not see, or that are no libraries here, are left out of both.
        let wanted: Vec<Uuid> = order.iter().copied().filter(|id| shown.contains(id)).collect();
        Ok(shown.iter().copied().filter(|id| order.contains(id)).eq(wanted.iter().copied()))
    }

    /// The banner of a library, `None` when it has none.
    pub fn library_image_url(&self, library: &media::Library) -> Option<String> {
        library.has_image.then(|| {
            sdks::item_image_url(
                &self.base,
                library.id,
                sdks::ImageType::Primary,
                &ImageQuery { max_width: Some(960), ..Default::default() },
            )
            .to_string()
        })
    }

    /// Whether the user has Live TV: among their views is one of that kind, which the server only
    /// adds when there are channels to watch and the user may watch them.
    pub async fn has_live_tv(&self) -> Result<bool> {
        let res = self.client.execute(sdks::GetUserViews { user_id: self.user_id }).await?;
        Ok(res.items.iter().any(|item| item.collection_type == Some(sdks::CollectionType::Livetv)))
    }

    /// Whether the server has music for the user: a view of that kind, else any album at all (a
    /// Remux server may not list one). Music is only offered where there is some.
    pub async fn has_music(&self) -> Result<bool> {
        let res = self.client.execute(sdks::GetUserViews { user_id: self.user_id }).await?;
        if res.items.iter().any(|item| item.collection_type == Some(sdks::CollectionType::Music)) {
            return Ok(true);
        }
        let query = MediaQuery::builder().limit(1).types(vec![media::MediaType::Album]).build();
        Ok(!self.media(&query).await?.is_empty())
    }

    /// The rows of the home screen from `views`: the user's libraries, in the order the server has
    /// for them (the user's own order, else the one the admin set). Libraries of what the app
    /// cannot show (music, playlists, collections of collections) are left out.
    pub fn catalogs_of(views: Vec<sdks::BaseItemDto>) -> Vec<Catalog> {
        let mut next_up = Catalog::new(CatalogId::NextUp, "Next Up");
        next_up.card_variant = media::CardVariant::Landscape;
        let libraries = views
            .into_iter()
            .filter(|item| {
                matches!(
                    item.collection_type,
                    None | Some(sdks::CollectionType::Movies | sdks::CollectionType::Tvshows | sdks::CollectionType::Mixed)
                )
            })
            .filter_map(|item| {
                let kind = match item.collection_type {
                    Some(sdks::CollectionType::Movies) => media::LibraryKind::Movies,
                    Some(sdks::CollectionType::Tvshows) => media::LibraryKind::Shows,
                    _ => media::LibraryKind::Mixed,
                };
                let mut catalog = Catalog::new(CatalogId::Collection(item.id), item.name?);
                catalog.library = Some(kind);
                Some(catalog)
            });
        std::iter::once(next_up).chain(libraries).collect()
    }

    /// Base query for item lookups: recursive, with the fields the UI needs.
    fn items_query(&self) -> GetItemsQuery {
        GetItemsQuery {
            user_id: Some(self.user_id),
            recursive: true,
            limit: Some(25),
            fields: Some(vec![
                ItemFields::ProviderIds,
                ItemFields::Genres,
                ItemFields::Overview,
                // For the page of a title, which opens with what the list has (see `media::recent`).
                // Not People: that is the cast, tens of persons for each of the items of a list.
                ItemFields::Studios,
                ItemFields::Taglines,
                ItemFields::PremiereDate,
                ItemFields::ProductionLocations,
                // Not MediaSources: a title can have dozens, each with its streams, which makes
                // an item many times as big. They are asked for when playing, see `media_sources`.
            ]),
            ..Default::default()
        }
    }
}

/// `GET /LiveTv/Programs`, and `/LiveTv/Programs/Recommended` for what is on now. Neither is in the
/// SDK; the filters go in the query as the server names them.
#[derive(Clone)]
struct GetPrograms {
    recommended: bool,
    params: Vec<(String, String)>,
}

impl Endpoint for GetPrograms {
    type Output = crate::sdks::QueryResult<crate::sdks::BaseItemDto>;

    fn path(&self) -> String {
        if self.recommended {
            "/livetv/programs/recommended".to_string()
        } else {
            "/livetv/programs".to_string()
        }
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        &self.params
    }
}

/// `item` as one the player can play: a trailer or extra video (kinds the app has no dedicated
/// page for) as a film, which it plays as.
fn playable(mut item: sdks::BaseItemDto) -> sdks::BaseItemDto {
    if matches!(
        item.type_,
        sdks::MediaType::Trailer | sdks::MediaType::Video | sdks::MediaType::MusicVideo
    ) {
        item.type_ = sdks::MediaType::Movie;
    }
    item
}

/// `GET /Items/{id}/LocalTrailers`: a title's own trailers (not in the SDK).
#[derive(Clone)]
struct GetLocalTrailers {
    id: Uuid,
    user_id: Uuid,
}

impl Endpoint for GetLocalTrailers {
    type Output = Vec<crate::sdks::BaseItemDto>;

    fn path(&self) -> String {
        format!("/items/{}/localtrailers", self.id.simple())
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        [("userId", self.user_id.simple().to_string())]
    }
}

/// `POST /Sessions/Logout`: the token stops being good, for every part that uses it.
#[derive(Clone)]
struct Logout;

impl Endpoint for Logout {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        "/sessions/logout".to_string()
    }

    fn method(&self) -> http::Method {
        http::Method::POST
    }
}

impl JellyfinServer {
    /// Ends the session at the server too, as Jellyfin does. An error is of no matter: the app
    /// is logged out either way.
    pub async fn log_out(&self) {
        let _ = self.client.execute(Logout).await;
    }

    async fn programs(&self, recommended: bool, params: Vec<(&str, String)>) -> Result<Vec<media::Program>> {
        let mut query = vec![("userId".to_string(), self.user_id.to_string())];
        query.extend(params.into_iter().map(|(name, value)| (name.to_string(), value)));
        let res = self.client.execute(GetPrograms { recommended, params: query }).await?;
        // A programme that is missing something is left out, not an error for the rest.
        Ok(res.items.into_iter().filter_map(|item| media::Program::try_from(item).ok()).collect())
    }

    /// What is on the air now, one for each channel.
    pub async fn programs_on_now(&self, limit: u32) -> Result<Vec<media::Program>> {
        self.programs(true, vec![("limit", limit.to_string()), ("isAiring", "true".to_string())]).await
    }

    /// What is on, and what is coming, of one kind: one for each channel, the first of it.
    pub async fn programs_of_kind(&self, kind: media::ProgramKind, limit: u32) -> Result<Vec<media::Program>> {
        let all = self
            .programs(
                false,
                vec![
                    (kind.param(), "true".to_string()),
                    ("hasAired", "false".to_string()),
                    ("limit", (limit * 4).to_string()),
                ],
            )
            .await?;
        let mut channels = std::collections::HashSet::new();
        let mut programs: Vec<media::Program> = all.into_iter().filter(|p| channels.insert(p.channel_id)).collect();
        programs.sort_by_key(|p| p.start);
        programs.truncate(limit as usize);
        Ok(programs)
    }

    /// What the channels have on between two moments, for the guide.
    pub async fn programs_between(
        &self,
        channels: &[Uuid],
        from: chrono::DateTime<chrono::Utc>,
        to: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<media::Program>> {
        let ids = channels.iter().map(|id| id.to_string()).collect::<Vec<_>>().join(",");
        self.programs(
            false,
            vec![
                ("channelIds", ids),
                ("minEndDate", from.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
                ("maxStartDate", to.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
                ("limit", "5000".to_string()),
            ],
        )
        .await
    }

    /// The URL of a channel's logo, for the programmes that are on it.
    pub fn channel_logo(&self, channel: Uuid) -> String {
        sdks::item_image_url(&self.base, channel, sdks::ImageType::Primary, &ImageQuery::default()).to_string()
    }

    /// Fetches timed or plain lyrics for an audio track (`GET /Audio/{id}/Lyrics`).
    /// Returns an empty vector when the server responds with 404 (no lyrics available).
    pub async fn lyrics(&self, item_id: Uuid) -> Result<Vec<LyricLine>> {
        match self.client.execute(GetLyrics { item_id }).await {
            Ok(dto) => Ok(dto
                .lyrics
                .into_iter()
                .map(|line| LyricLine {
                    start_ms: line.start.map(|ticks| ticks as f64 / 10_000.0),
                    text: line.text,
                })
                .collect()),
            Err(sdks::ApiError::Http { status: 404, .. }) => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// Builds an instant mix starting from a track, album, or artist (`GET /Items/{id}/InstantMix`).
    pub async fn instant_mix(&self, item_id: Uuid, limit: i32) -> Result<Vec<Media>> {
        let res = self
            .client
            .execute(GetInstantMix {
                item_id,
                user_id: self.user_id,
                limit: limit.clamp(1, 200),
            })
            .await?;
        Ok(res.items.into_iter().filter_map(|item| Media::try_from(item).ok()).collect())
    }

    /// Returns similar movies or series for "More like this" (`GET /Items/{id}/Similar`).
    pub async fn similar(&self, item_id: Uuid, limit: i32) -> Result<Vec<Media>> {
        let res = self
            .client
            .execute(GetSimilarItems {
                item_id,
                user_id: self.user_id,
                limit: limit.clamp(1, 50),
            })
            .await?;
        Ok(res.items.into_iter().filter_map(|item| Media::try_from(item).ok()).collect())
    }

    /// Fetches chapter markers and Jellyfin 10.9+ Trickplay sprite metadata for `item_id`
    /// (`GET /Users/{uid}/Items/{id}?Fields=Chapters,Trickplay`).
    pub async fn item_chapters_and_trickplay(
        &self,
        item_id: Uuid,
        source_id: Uuid,
    ) -> Result<(Vec<crate::player::chapters::Chapter>, Option<crate::player::chapters::TrickplayInfo>)> {
        let value = match self
            .client
            .execute(GetItemChaptersAndTrickplay {
                user_id: self.user_id,
                item_id,
            })
            .await
        {
            Ok(value) => value,
            Err(sdks::ApiError::Http { status: 404 | 405, .. }) => return Ok((Vec::new(), None)),
            Err(error) => return Err(error.into()),
        };
        let chapters = crate::player::chapters::parse_chapters_from_json(&value);
        let trickplay = crate::player::chapters::parse_trickplay_from_json(&value, source_id);
        Ok((chapters, trickplay))
    }

    /// Searches remote subtitle providers configured on the server
    /// (`GET /Items/{item_id}/RemoteSearch/Subtitles/{language}`).
    pub async fn search_remote_subtitles(&self, item_id: Uuid, language: &str) -> Result<Vec<RemoteSubtitle>> {
        let lang = language.trim().to_ascii_lowercase();
        if !is_valid_subtitle_language(&lang) {
            return Err(anyhow!("Invalid subtitle language code (expected 2–3 ASCII letters)"));
        }
        let value = self
            .client
            .execute(GetRemoteSubtitles {
                item_id,
                language: lang,
            })
            .await?;
        Ok(parse_remote_subtitles_from_json(&value))
    }

    /// Downloads a remote subtitle onto the server
    /// (`POST /Items/{item_id}/RemoteSearch/Subtitles/{subtitle_id}`).
    pub async fn download_remote_subtitle(&self, item_id: Uuid, subtitle_id: &str) -> Result<()> {
        let trimmed = subtitle_id.trim();
        if !is_valid_remote_subtitle_id(trimmed) {
            return Err(anyhow!("Invalid remote subtitle id"));
        }
        let encoded = encode_path_segment(trimmed);
        self.client
            .execute(DownloadRemoteSubtitle {
                item_id,
                subtitle_id_encoded: encoded,
            })
            .await?;
        Ok(())
    }

    /// Special features / extras for a movie or series
    /// (`GET /Users/{uid}/Items/{item_id}/SpecialFeatures`).
    pub async fn special_features(&self, item_id: Uuid) -> Result<Vec<Media>> {
        match self
            .client
            .execute(GetSpecialFeatures {
                user_id: self.user_id,
                item_id,
            })
            .await
        {
            Ok(items) => Ok(items
                .into_iter()
                .filter_map(|item| Media::try_from(playable(item)).ok())
                .collect()),
            Err(sdks::ApiError::Http { status: 404 | 405, .. }) => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// Upcoming episodes for followed/library shows (`GET /Shows/Upcoming?UserId={uid}&Limit={limit}`).
    pub async fn upcoming_episodes(&self, limit: i32) -> Result<Vec<Media>> {
        match self
            .client
            .execute(GetUpcomingEpisodes {
                user_id: self.user_id,
                limit: limit.clamp(1, 50),
            })
            .await
        {
            Ok(res) => Ok(res.items.into_iter().filter_map(|item| Media::try_from(item).ok()).collect()),
            Err(sdks::ApiError::Http { status: 404 | 405, .. }) => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// Sets or clears the user's like/dislike rating for `item_id`
    /// (`POST /Users/{uid}/Items/{item_id}/Rating?Likes=true|false` or `DELETE .../Rating`).
    pub async fn set_user_like(&self, item_id: Uuid, likes: Option<bool>) -> Result<()> {
        self.client
            .execute(SetUserRating {
                user_id: self.user_id,
                item_id,
                likes,
            })
            .await?;
        crate::user_data::changed([Some(item_id), None, None]);
        Ok(())
    }

    /// Lists active Watch Together / SyncPlay groups (`GET /SyncPlay/List`).
    pub async fn sync_play_list(&self) -> Result<Vec<crate::player::sync_room::SyncGroup>> {
        match self.client.execute(SyncPlayList).await {
            Ok(value) => Ok(crate::player::sync_room::parse_sync_groups_json(&value)),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Creates a new Watch Together / SyncPlay group (`POST /SyncPlay/New`), returning the
    /// server-assigned [`SyncGroup`] when present in the response body.
    pub async fn sync_play_new(&self, group_name: &str) -> Result<Option<crate::player::sync_room::SyncGroup>> {
        let name = crate::player::sync_room::sanitize_room_name(group_name)
            .ok_or_else(|| anyhow!("Enter a room name (1–48 characters)."))?;
        match self.client.execute(SyncPlayNew { group_name: name }).await {
            Ok(value) => Ok(crate::player::sync_room::parse_sync_group_json(&value, None)),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Joins an existing SyncPlay group (`POST /SyncPlay/Join`).
    pub async fn sync_play_join(&self, group_id: &str) -> Result<()> {
        let group_id = group_id.trim();
        if group_id.is_empty() {
            return Err(anyhow!("Missing room id."));
        }
        match self
            .client
            .execute(SyncPlayJoin {
                group_id: group_id.to_owned(),
            })
            .await
        {
            Ok(_) => Ok(()),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Leaves the active SyncPlay group (`POST /SyncPlay/Leave`).
    pub async fn sync_play_leave(&self) -> Result<()> {
        match self.client.execute(SyncPlayAction::Leave).await {
            Ok(_) => Ok(()),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Broadcasts a SyncPlay pause command (`POST /SyncPlay/Pause`).
    pub async fn sync_play_pause(&self) -> Result<()> {
        match self.client.execute(SyncPlayAction::Pause).await {
            Ok(_) => Ok(()),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Broadcasts a SyncPlay unpause/play command (`POST /SyncPlay/Unpause`).
    pub async fn sync_play_unpause(&self) -> Result<()> {
        match self.client.execute(SyncPlayAction::Unpause).await {
            Ok(_) => Ok(()),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Broadcasts a SyncPlay seek command (`POST /SyncPlay/Seek`).
    pub async fn sync_play_seek(&self, position_ms: f64) -> Result<()> {
        let ticks = (position_ms.max(0.0) * 10_000.0).round() as i64;
        match self.client.execute(SyncPlaySeek { position_ticks: ticks }).await {
            Ok(_) => Ok(()),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Reports client playback readiness to the SyncPlay group (`POST /SyncPlay/Ready`) so
    /// Jellyfin transitions the room out of `Waiting` after join, queue update, or remote seek.
    pub async fn sync_play_ready(
        &self,
        position_ms: f64,
        is_playing: bool,
        playlist_item_id: Option<&str>,
    ) -> Result<()> {
        let ticks = (position_ms.max(0.0) * 10_000.0).round() as i64;
        let when = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let item_id = playlist_item_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("00000000-0000-0000-0000-000000000000")
            .to_owned();
        match self
            .client
            .execute(SyncPlayReady {
                when,
                position_ticks: ticks,
                is_playing,
                playlist_item_id: item_id,
            })
            .await
        {
            Ok(_) => Ok(()),
            Err(sdks::ApiError::Http { status: 404 | 405 | 501, .. }) => {
                Err(anyhow!(crate::player::sync_room::SYNC_PLAY_UNAVAILABLE_MSG))
            }
            Err(error) => Err(error.into()),
        }
    }
}

/// A remote subtitle result returned by `GET /Items/{item_id}/RemoteSearch/Subtitles/{language}`.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteSubtitle {
    pub id: String,
    pub name: String,
    pub language: Option<String>,
    pub provider: Option<String>,
    pub format: Option<String>,
    pub downloads: Option<i32>,
    pub is_hash_match: bool,
}

pub fn is_valid_subtitle_language(lang: &str) -> bool {
    (2..=3).contains(&lang.len()) && lang.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Validates a remote subtitle id before path-segment interpolation, rejecting empty, dot-segment
/// (`.` / `..`), and raw path-separator values.
pub fn is_valid_remote_subtitle_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains('/')
        && !trimmed.contains('\\')
}

pub fn encode_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn parse_remote_subtitles_from_json(value: &serde_json::Value) -> Vec<RemoteSubtitle> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|entry| {
            let obj = entry.as_object()?;
            let id = obj
                .get("Id")
                .or_else(|| obj.get("id"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            let name = obj
                .get("Name")
                .or_else(|| obj.get("name"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&id)
                .to_owned();
            let language = obj
                .get("ThreeLetterISOLanguageName")
                .or_else(|| obj.get("threeLetterISOLanguageName"))
                .or_else(|| obj.get("Language"))
                .or_else(|| obj.get("language"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let provider = obj
                .get("ProviderName")
                .or_else(|| obj.get("providerName"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let format = obj
                .get("Format")
                .or_else(|| obj.get("format"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let downloads = obj
                .get("DownloadCount")
                .or_else(|| obj.get("downloadCount"))
                .and_then(serde_json::Value::as_i64)
                .and_then(|n| i32::try_from(n).ok());
            let is_hash_match = obj
                .get("IsHashMatch")
                .or_else(|| obj.get("isHashMatch"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            Some(RemoteSubtitle {
                id,
                name,
                language,
                provider,
                format,
                downloads,
                is_hash_match,
            })
        })
        .collect()
}

/// One line of track lyrics (synced when `start_ms` is present, plain otherwise).
#[derive(Clone, Debug, PartialEq)]
pub struct LyricLine {
    pub start_ms: Option<f64>,
    pub text: String,
}

/// Returns the index of the active timed lyric line at `position_ms`, or `None` when lyrics are
/// unsynced or playback has not yet reached the first timed line.
pub fn active_lyric_index(lines: &[LyricLine], position_ms: f64) -> Option<usize> {
    if !position_ms.is_finite() {
        return None;
    }
    let mut best: Option<(usize, f64)> = None;
    for (idx, line) in lines.iter().enumerate() {
        if let Some(start) = line.start_ms
            && start.is_finite()
            && start <= position_ms
            && best.is_none_or(|(_, best_start)| start >= best_start)
        {
            best = Some((idx, start));
        }
    }
    best.map(|(idx, _)| idx)
}

/// `GET /Audio/{id}/Lyrics`: synced or plain track lyrics.
#[derive(Clone)]
struct GetLyrics {
    item_id: Uuid,
}

impl Endpoint for GetLyrics {
    type Output = sdks::LyricDto;

    fn path(&self) -> String {
        format!("/Audio/{}/Lyrics", self.item_id.simple())
    }
}

/// `GET /Items/{id}/InstantMix`: music radio queue seeded from a track, album, or artist.
#[derive(Clone)]
struct GetInstantMix {
    item_id: Uuid,
    user_id: Uuid,
    limit: i32,
}

impl Endpoint for GetInstantMix {
    type Output = sdks::QueryResult<sdks::BaseItemDto>;

    fn path(&self) -> String {
        format!("/Items/{}/InstantMix", self.item_id.simple())
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        [
            ("userId", self.user_id.simple().to_string()),
            ("limit", self.limit.to_string()),
        ]
    }
}

/// `GET /Items/{id}/Similar`: similar items for "More like this" (works on Remux and Jellyfin).
#[derive(Clone)]
struct GetSimilarItems {
    item_id: Uuid,
    user_id: Uuid,
    limit: i32,
}

impl Endpoint for GetSimilarItems {
    type Output = sdks::QueryResult<sdks::BaseItemDto>;

    fn path(&self) -> String {
        format!("/Items/{}/Similar", self.item_id.simple())
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        [
            ("userId", self.user_id.simple().to_string()),
            ("limit", self.limit.to_string()),
        ]
    }
}

/// `GET /Users/{uid}/Items/{id}?Fields=Chapters,Trickplay`: lightweight chapter & trickplay lookup.
#[derive(Clone)]
struct GetItemChaptersAndTrickplay {
    user_id: Uuid,
    item_id: Uuid,
}

impl Endpoint for GetItemChaptersAndTrickplay {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        format!("/Users/{}/Items/{}", self.user_id.simple(), self.item_id.simple())
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        [("Fields", "Chapters,Trickplay")]
    }
}

/// `GET /Items/{id}/RemoteSearch/Subtitles/{language}`: search remote subtitle providers.
#[derive(Clone)]
struct GetRemoteSubtitles {
    item_id: Uuid,
    language: String,
}

impl Endpoint for GetRemoteSubtitles {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        format!("/Items/{}/RemoteSearch/Subtitles/{}", self.item_id.simple(), self.language)
    }
}

/// `POST /Items/{id}/RemoteSearch/Subtitles/{subtitle_id}`: download a remote subtitle.
#[derive(Clone)]
struct DownloadRemoteSubtitle {
    item_id: Uuid,
    subtitle_id_encoded: String,
}

impl Endpoint for DownloadRemoteSubtitle {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        format!(
            "/Items/{}/RemoteSearch/Subtitles/{}",
            self.item_id.simple(),
            self.subtitle_id_encoded
        )
    }

    fn method(&self) -> http::Method {
        http::Method::POST
    }
}

/// `GET /Users/{uid}/Items/{id}/SpecialFeatures`: extras & special features for a title.
#[derive(Clone)]
struct GetSpecialFeatures {
    user_id: Uuid,
    item_id: Uuid,
}

impl Endpoint for GetSpecialFeatures {
    type Output = Vec<sdks::BaseItemDto>;

    fn path(&self) -> String {
        format!(
            "/Users/{}/Items/{}/SpecialFeatures",
            self.user_id.simple(),
            self.item_id.simple()
        )
    }
}

/// `GET /Shows/Upcoming?UserId={uid}&Limit={limit}`: upcoming episodes across library shows.
#[derive(Clone)]
struct GetUpcomingEpisodes {
    user_id: Uuid,
    limit: i32,
}

impl Endpoint for GetUpcomingEpisodes {
    type Output = sdks::QueryResult<sdks::BaseItemDto>;

    fn path(&self) -> String {
        "/Shows/Upcoming".to_owned()
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        [
            ("UserId", self.user_id.simple().to_string()),
            ("Limit", self.limit.to_string()),
        ]
    }
}

/// `POST /Users/{uid}/Items/{id}/Rating?Likes=true|false` or `DELETE .../Rating`.
#[derive(Clone)]
struct SetUserRating {
    user_id: Uuid,
    item_id: Uuid,
    likes: Option<bool>,
}

impl Endpoint for SetUserRating {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        format!(
            "/Users/{}/Items/{}/Rating",
            self.user_id.simple(),
            self.item_id.simple()
        )
    }

    fn method(&self) -> http::Method {
        if self.likes.is_some() {
            http::Method::POST
        } else {
            http::Method::DELETE
        }
    }

    fn query_params(&self) -> impl serde::Serialize + '_ {
        self.likes
            .map(|likes| vec![("Likes", if likes { "true" } else { "false" })])
            .unwrap_or_default()
    }
}

/// `GET /SyncPlay/List`: lists active Watch Together / SyncPlay rooms.
#[derive(Clone)]
struct SyncPlayList;

impl Endpoint for SyncPlayList {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        "/SyncPlay/List".to_owned()
    }
}

/// `POST /SyncPlay/New`: creates a new Watch Together / SyncPlay room.
#[derive(Clone)]
struct SyncPlayNew {
    group_name: String,
}

impl Endpoint for SyncPlayNew {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        "/SyncPlay/New".to_owned()
    }

    fn method(&self) -> http::Method {
        http::Method::POST
    }

    fn body(&self) -> remux_sdks::Body {
        remux_sdks::Body::Json(serde_json::json!({ "GroupName": self.group_name }))
    }
}

/// `POST /SyncPlay/Join`: joins an existing SyncPlay room.
#[derive(Clone)]
struct SyncPlayJoin {
    group_id: String,
}

impl Endpoint for SyncPlayJoin {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        "/SyncPlay/Join".to_owned()
    }

    fn method(&self) -> http::Method {
        http::Method::POST
    }

    fn body(&self) -> remux_sdks::Body {
        remux_sdks::Body::Json(serde_json::json!({ "GroupId": self.group_id }))
    }
}

/// `POST /SyncPlay/{Leave,Pause,Unpause}`.
#[derive(Clone, Copy)]
enum SyncPlayAction {
    Leave,
    Pause,
    Unpause,
}

impl Endpoint for SyncPlayAction {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        match self {
            Self::Leave => "/SyncPlay/Leave".to_owned(),
            Self::Pause => "/SyncPlay/Pause".to_owned(),
            Self::Unpause => "/SyncPlay/Unpause".to_owned(),
        }
    }

    fn method(&self) -> http::Method {
        http::Method::POST
    }
}

/// `POST /SyncPlay/Seek`: seeks the SyncPlay room to `position_ticks`.
#[derive(Clone)]
struct SyncPlaySeek {
    position_ticks: i64,
}

impl Endpoint for SyncPlaySeek {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        "/SyncPlay/Seek".to_owned()
    }

    fn method(&self) -> http::Method {
        http::Method::POST
    }

    fn body(&self) -> remux_sdks::Body {
        remux_sdks::Body::Json(serde_json::json!({ "PositionTicks": self.position_ticks }))
    }
}

/// `POST /SyncPlay/Ready`: reports client readiness to the active SyncPlay group.
#[derive(Clone)]
struct SyncPlayReady {
    when: String,
    position_ticks: i64,
    is_playing: bool,
    playlist_item_id: String,
}

impl Endpoint for SyncPlayReady {
    type Output = serde_json::Value;

    fn path(&self) -> String {
        "/SyncPlay/Ready".to_owned()
    }

    fn method(&self) -> http::Method {
        http::Method::POST
    }

    fn body(&self) -> remux_sdks::Body {
        remux_sdks::Body::Json(serde_json::json!({
            "When": self.when,
            "PositionTicks": self.position_ticks,
            "IsPlaying": self.is_playing,
            "PlaylistItemId": self.playlist_item_id,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_lyric_index_tracks_timed_lines_and_handles_unsynced() {
        let synced = vec![
            LyricLine { start_ms: Some(1_000.0), text: "First".to_owned() },
            LyricLine { start_ms: Some(5_000.0), text: "Second".to_owned() },
            LyricLine { start_ms: Some(10_500.0), text: "Third".to_owned() },
        ];
        assert_eq!(active_lyric_index(&synced, 500.0), None);
        assert_eq!(active_lyric_index(&synced, 1_000.0), Some(0));
        assert_eq!(active_lyric_index(&synced, 4_999.0), Some(0));
        assert_eq!(active_lyric_index(&synced, 5_000.0), Some(1));
        assert_eq!(active_lyric_index(&synced, 20_000.0), Some(2));
        assert_eq!(active_lyric_index(&synced, f64::NAN), None);

        let plain = vec![
            LyricLine { start_ms: None, text: "Line one".to_owned() },
            LyricLine { start_ms: None, text: "Line two".to_owned() },
        ];
        assert_eq!(active_lyric_index(&plain, 5_000.0), None);
        assert_eq!(active_lyric_index(&[], 5_000.0), None);
    }

    #[test]
    fn merge_watch_providers_intersects_and_falls_back_cleanly() {
        assert_eq!(provider_tag("Netflix"), "provider:Netflix");
        assert_eq!(provider_tag(" Apple TV+ "), "provider:Apple TV+");

        let api = vec![
            sdks::WatchProviderItem {
                provider_id: 8,
                provider_name: "Netflix".into(),
                logo_path: Some("/netflix.png".into()),
                color: Some("#E50914".into()),
            },
            sdks::WatchProviderItem {
                provider_id: 337,
                provider_name: "Disney+".into(),
                logo_path: Some("/disney.png".into()),
                color: None,
            },
        ];
        let tags = vec![
            "other-tag".into(),
            "provider:Netflix".into(),
            "PROVIDER:Apple TV+".into(),
        ];

        // Intersects API metadata with library provider tags and appends extra tag-only providers.
        let merged = merge_watch_providers(api.clone(), tags.clone());
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, 8);
        assert_eq!(merged[0].name, "Netflix");
        assert_eq!(merged[0].color.as_deref(), Some("#E50914"));
        assert_eq!(merged[1].id, 0);
        assert_eq!(merged[1].name, "Apple TV+");

        // Non-admin / 403 fallback: derives providers strictly from `provider:*` tags.
        let tag_only = merge_watch_providers(vec![], tags);
        assert_eq!(tag_only.len(), 2);
        assert_eq!(tag_only[0].name, "Netflix");
        assert_eq!(tag_only[1].name, "Apple TV+");

        // API-only when library has no provider tags yet.
        let api_only = merge_watch_providers(api, vec![]);
        assert_eq!(api_only.len(), 2);
        assert_eq!(api_only[1].id, 337);

        // Neither present -> empty.
        assert!(merge_watch_providers(vec![], vec![]).is_empty());

        // Multibyte Unicode tags whose UTF-8 boundaries cross byte index 9 must never panic.
        let unicode_tags = vec![
            "日本語テスト映画".into(),
            "кириллица".into(),
            "🎬🎬🎬アニメ".into(),
            "pRoViDeR:MUBI".into(),
        ];
        let unicode_merged = merge_watch_providers(vec![], unicode_tags);
        assert_eq!(unicode_merged.len(), 1);
        assert_eq!(unicode_merged[0].name, "MUBI");
    }

    #[test]
    fn remote_subtitle_validation_encoding_and_parsing() {
        assert!(is_valid_subtitle_language("eng"));
        assert!(is_valid_subtitle_language("en"));
        assert!(is_valid_subtitle_language("JPN"));
        assert!(!is_valid_subtitle_language(""));
        assert!(!is_valid_subtitle_language("e"));
        assert!(!is_valid_subtitle_language("engl"));
        assert!(!is_valid_subtitle_language("en-US"));
        assert!(!is_valid_subtitle_language("../eng"));

        assert!(is_valid_remote_subtitle_id("os_12345"));
        assert!(is_valid_remote_subtitle_id("sub.123-abc"));
        assert!(!is_valid_remote_subtitle_id(""));
        assert!(!is_valid_remote_subtitle_id("   "));
        assert!(!is_valid_remote_subtitle_id("."));
        assert!(!is_valid_remote_subtitle_id(".."));
        assert!(!is_valid_remote_subtitle_id("a/b"));
        assert!(!is_valid_remote_subtitle_id("a\\b"));

        assert_eq!(encode_path_segment("abc_123-4.5~"), "abc_123-4.5~");
        assert_eq!(encode_path_segment("sub/id?a=1 b"), "sub%2Fid%3Fa%3D1%20b");

        let payload = serde_json::json!([
            {
                "Id": "os_123/456",
                "Name": "Movie.2024.WEB-DL.eng.srt",
                "ThreeLetterISOLanguageName": "eng",
                "ProviderName": "OpenSubtitles",
                "Format": "srt",
                "DownloadCount": 1420,
                "IsHashMatch": true
            },
            {
                "Id": "subdl_9",
                "Name": "",
                "Language": "jpn",
                "ProviderName": "SubDL",
                "Format": "ass",
                "DownloadCount": 12
            },
            {
                "Name": "Missing id"
            }
        ]);
        let parsed = parse_remote_subtitles_from_json(&payload);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "os_123/456");
        assert_eq!(parsed[0].name, "Movie.2024.WEB-DL.eng.srt");
        assert_eq!(parsed[0].language.as_deref(), Some("eng"));
        assert_eq!(parsed[0].provider.as_deref(), Some("OpenSubtitles"));
        assert_eq!(parsed[0].format.as_deref(), Some("srt"));
        assert_eq!(parsed[0].downloads, Some(1420));
        assert!(parsed[0].is_hash_match);
        assert_eq!(parsed[1].name, "subdl_9");
        assert_eq!(parsed[1].language.as_deref(), Some("jpn"));
        assert!(!parsed[1].is_hash_match);
    }
}
