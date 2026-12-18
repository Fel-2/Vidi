use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub url: String,
    pub channel: String,
    pub channel_url: String,
    pub upload_date: String,
    pub duration_string: String,
    pub view_count: Option<u64>,
    pub thumbnail: String,
    pub playlist_url: Option<String>,
    pub playlist_title: Option<String>,
    pub description: Option<String>,
    pub timestamp: Option<i64>,
    #[serde(default)]
    pub is_short: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Channel {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub avatar: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Platform {
    #[default]
    Youtube,
    Peertube,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomPlaylist {
    pub name: String,
    #[serde(rename = "playlistUrl")]
    pub playlist_url: String,
    #[serde(rename = "playlistWatchUrl")]
    pub playlist_watch_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SavedVideos {
    pub entries: Vec<Video>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecentVideos {
    pub entries: Vec<Video>,
}

#[derive(Debug, Clone, Default)]
pub struct TwitchStream {
    pub login: String,
    pub title: String,
    pub game: String,
    pub viewers: u64,
    pub is_live: bool,
    pub uptime: String,
}

#[derive(Debug, Clone, Default)]
pub struct TwitchGame {
    pub name: String,
    pub viewers: u64,
    pub box_art: String,
}

#[derive(Debug, Clone, Default)]
pub struct TwitchVod {
    pub id: String,
    pub title: String,
    pub duration: String,
    pub upload_date: String,
    pub thumbnail: String,
    pub url: String,
    pub view_count: u64,
    pub game: String,
}

#[derive(Debug, Clone, Default)]
pub struct KickStream {
    pub slug: String,
    pub title: String,
    pub category: String,
    pub viewers: u64,
    pub is_live: bool,
    pub uptime: String,
    pub avatar: String,
    pub thumbnail: String,
}

#[derive(Debug, Clone, Default)]
pub struct KickCategory {
    pub name: String,
    pub slug: String,
    pub icon: String,
}

#[derive(Debug, Clone, Default)]
pub struct KickVod {
    pub id: String,
    pub title: String,
    pub duration: String,
    pub upload_date: String,
    pub thumbnail: String,
    pub url: String,
    pub view_count: u64,
    pub game: String,
}

#[derive(Debug, Clone)]
pub struct SubFeedLoadMore {
    pub subs: Vec<String>,
    pub next_playlist_end: u32,
    pub label: String,
    pub platform: Platform,
}

#[derive(Debug, Clone)]
pub struct ChannelTabLoadMore {
    pub url: String,
    pub context: super::app::ListContext,
    pub title: String,
    pub current_playlist_end: u32,
    pub page_size: u32,
    pub label: String,
}

#[derive(Debug, Clone)]
pub enum ItemData {
    Video(Video),
    TwitchStream(TwitchStream),
    TwitchVod(TwitchVod),
    TwitchGame(TwitchGame),
    KickStream(KickStream),
    KickVod(KickVod),
    KickCategory(KickCategory),
    Channel(Channel),
    CustomPlaylist(CustomPlaylist),
    Text(String),
}

#[derive(Debug, Clone)]
pub struct ListItem {
    pub display: String,
    pub data: ItemData,
}
