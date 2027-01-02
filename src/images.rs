use porygon_z::safe_text;
use reqwest::{Client, RequestBuilder, StatusCode, Url, header::RETRY_AFTER};
use serde::Deserialize;
use serenity::all::{CreateActionRow, CreateButton, CreateEmbed, UserId};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::{Mutex, OnceCell, Semaphore},
    time::Instant,
};

fn google_link(query: &str) -> String {
    Url::parse_with_params(
        "https://www.google.com/search",
        &[("udm", "2"), ("safe", "active"), ("q", query)],
    )
    .expect("fixed Google search endpoint")
    .into()
}

struct Preview {
    title: String,
    page: String,
    thumbnail: String,
    credit: String,
    original: Option<String>,
}

#[derive(Deserialize)]
struct Results {
    results: Vec<Image>,
}

#[derive(Deserialize)]
struct Image {
    id: String,
    title: Option<String>,
    creator: Option<String>,
    url: Option<String>,
    license: Option<String>,
    license_version: Option<String>,
    mature: Option<bool>,
}

impl Image {
    fn suitable(&self) -> bool {
        self.mature == Some(false)
            && self.id.len() == 36
            && self.id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
    }

    fn preview(self) -> Option<Preview> {
        if !self.suitable() {
            return None;
        }
        let author = self.creator.as_deref().unwrap_or("Unknown creator");
        let license = self
            .license
            .as_deref()
            .unwrap_or("See source")
            .to_uppercase();
        let version = self.license_version.as_deref().unwrap_or("");
        Some(Preview {
            title: self.title.unwrap_or_default(),
            original: self.url.as_deref().and_then(web_url).map(Into::into),
            page: format!("https://openverse.org/image/{}", self.id),
            thumbnail: format!("https://api.openverse.org/v1/images/{}/thumb/", self.id),
            credit: format!(
                "{} · {} {} · Openverse",
                safe_text(author),
                safe_text(&license),
                safe_text(version)
            ),
        })
    }
}

// Bing's public results are HTML, not a versioned API. Read only the quoted
// metadata on image cards. Ignore scripts, arbitrary image hosts and malformed cards.
#[derive(Deserialize)]
struct BingCard {
    purl: String,
    turl: String,
    murl: Option<String>,
    t: Option<String>,
    title: Option<String>,
}

fn web_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let domain = url.domain()?;
    (url.scheme() == "https"
        && domain.contains('.')
        && !domain.ends_with(".local")
        && !domain.ends_with(".localhost")
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.as_str().len() <= 2048)
        .then_some(url)
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let (_, value) = tag.split_once(name)?;
    let (quote, rest) = value.split_at_checked(1)?;
    if !matches!(quote, "\"" | "'") {
        return None;
    }
    Some(rest.split_once(quote)?.0)
}

fn bing_card(tag: &str, query: &str) -> Option<Preview> {
    if !attribute(tag, " class=")?
        .split_whitespace()
        .any(|c| c == "iusc")
    {
        return None;
    }
    let data = attribute(tag, " m=")?;
    if data.len() > 32 * 1024 {
        return None;
    }
    let json = data
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let card: BingCard = serde_json::from_str(&json).ok()?;
    let page = web_url(&card.purl)?;
    let thumb = web_url(&card.turl)?;
    let host = thumb.domain()?;
    if !(host.ends_with(".mm.bing.net") || host == "th.bing.com" || host == "th.bing.net") {
        return None;
    }
    let source = page.domain()?.trim_start_matches("www.");
    let credit = format!("{} · Bing Images", safe_text(source));
    let title = card
        .t
        .or(card.title)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| query.to_owned());
    Some(Preview {
        title,
        page: page.into(),
        original: card.murl.as_deref().and_then(web_url).map(Into::into),
        thumbnail: thumb.into(),
        credit,
    })
}

fn bing_previews(body: &str, query: &str) -> Vec<Preview> {
    let mut seen = std::collections::HashSet::new();
    body.split("<a ")
        .skip(1)
        .filter_map(|tail| tail.split_once('>'))
        .filter_map(|(tag, _)| bing_card(&format!(" {tag}"), query))
        .filter(|image| seen.insert(image.thumbnail.clone()))
        .take(10)
        .collect()
}

#[derive(Clone, Copy, Debug)]
enum Provider {
    Bing,
    Openverse,
}

#[derive(Default)]
pub(crate) struct Cooldown(Mutex<Option<Instant>>);

impl Cooldown {
    pub(crate) async fn remaining_seconds(&self) -> u64 {
        self.0.lock().await.map_or(0, |until| {
            let remaining = until.saturating_duration_since(Instant::now());
            remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
        })
    }

    pub(crate) async fn active(&self) -> bool {
        self.remaining_seconds().await > 0
    }

    pub(crate) async fn extend(&self, until: Instant) {
        let mut deadline = self.0.lock().await;
        // Concurrent replies can arrive in any order. Never shorten Retry-After.
        *deadline = (*deadline).max(Some(until));
    }
}

impl Provider {
    fn request(self, client: &Client, query: &str) -> RequestBuilder {
        let url = match self {
            Self::Bing => Url::parse_with_params(
                "https://www.bing.com/images/async",
                [
                    ("q", query),
                    ("mmasync", "1"),
                    ("first", "1"),
                    ("count", "20"),
                    ("adlt", "strict"),
                    ("setlang", "en"),
                    ("cc", "US"),
                ],
            ),
            Self::Openverse => Url::parse_with_params(
                "https://api.openverse.org/v1/images/",
                [("q", query), ("page_size", "10"), ("mature", "false")],
            ),
        }
        .expect("fixed image search endpoint");
        client.get(url)
    }

    fn decode(self, body: &[u8], query: &str) -> Vec<Preview> {
        match self {
            Self::Bing => bing_previews(&String::from_utf8_lossy(body), query),
            Self::Openverse => serde_json::from_slice::<Results>(body)
                .map(|r| {
                    r.results
                        .into_iter()
                        .filter_map(Image::preview)
                        .take(10)
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    async fn fetch(
        self,
        client: &Client,
        query: &str,
        cooldown: &Cooldown,
    ) -> Option<Vec<Preview>> {
        if cooldown.active().await {
            return None;
        }
        let mut response = self
            .request(client, query)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .ok()?;
        let status = response.status();
        if !status.is_success() {
            if matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS
                    | StatusCode::FORBIDDEN
                    | StatusCode::SERVICE_UNAVAILABLE
            ) {
                let seconds = response
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|h| h.to_str().ok())
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(60)
                    .max(1);
                cooldown
                    .extend(Instant::now() + Duration::from_secs(seconds.into()))
                    .await;
            }
            crate::ops::record(match self {
                Self::Bing => "Bing Images returned an error.",
                Self::Openverse => "Openverse returned an error.",
            });
            eprintln!("{self:?} image search returned HTTP {}.", status.as_u16());
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > 2 * 1024 * 1024 {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        Some(self.decode(&body, query))
    }
}

pub struct Page {
    pub embed: CreateEmbed,
    pub buttons: Vec<CreateActionRow>,
}

struct Hit {
    id: u64,
    query: String,
    expires: Instant,
    images: Arc<[Preview]>,
}

type Lookup = Arc<OnceCell<Arc<[Preview]>>>;
const MAX_PARALLEL_LOOKUPS: usize = 4;

#[derive(Default)]
struct Cache {
    recent: VecDeque<Hit>,
    pending: HashMap<String, Lookup>,
}

pub struct Images {
    cache: Mutex<Cache>,
    bing: Cooldown,
    openverse: Cooldown,
    requests: Semaphore,
}

impl Default for Images {
    fn default() -> Self {
        Self {
            cache: Mutex::default(),
            bing: Cooldown::default(),
            openverse: Cooldown::default(),
            requests: Semaphore::new(MAX_PARALLEL_LOOKUPS),
        }
    }
}

impl Images {
    pub async fn diagnostics(&self) -> String {
        format!(
            "Bing {}  ·  Openverse {}",
            self.bing.remaining_seconds().await,
            self.openverse.remaining_seconds().await
        )
    }

    pub async fn search(&self, client: &Client, query: &str, index: usize, user: UserId) -> Page {
        let images = self
            .lookup(query, async {
                let images = Provider::Bing
                    .fetch(client, query, &self.bing)
                    .await
                    .unwrap_or_default();
                if images.is_empty() {
                    Provider::Openverse
                        .fetch(client, query, &self.openverse)
                        .await
                        .unwrap_or_default()
                } else {
                    images
                }
            })
            .await;
        let id = self
            .cache
            .lock()
            .await
            .recent
            .iter()
            .find(|h| Arc::ptr_eq(&h.images, &images))
            .map(|h| h.id);
        page(&images, index, query, user, id)
    }

    pub async fn navigate(&self, key: &str, user: UserId) -> Result<Page, &'static str> {
        let expired = "That image search has expired. Run /image again.";
        let mut parts = key.split(':');
        let Some("image") = parts.next() else {
            return Err(expired);
        };
        let id: u64 = parts.next().and_then(|v| v.parse().ok()).ok_or(expired)?;
        if parts.next().and_then(|v| v.parse::<u64>().ok()) != Some(user.get()) {
            return Err("Only the person who searched can page through these results.");
        }
        let index: usize = parts.next().and_then(|v| v.parse().ok()).ok_or(expired)?;
        let cache = self.cache.lock().await;
        let hit = cache
            .recent
            .iter()
            .find(|hit| hit.id == id && hit.expires > Instant::now())
            .ok_or(expired)?;
        if index >= hit.images.len() || parts.next().is_some() {
            return Err(expired);
        }
        Ok(page(&hit.images, index, &hit.query, user, Some(id)))
    }

    async fn lookup(
        &self,
        query: &str,
        fetch: impl Future<Output = Vec<Preview>>,
    ) -> Arc<[Preview]> {
        let key = query
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let lookup = {
            let mut cache = self.cache.lock().await;
            let now = Instant::now();
            cache.recent.retain(|h| h.expires > now);
            if let Some(hit) = cache.recent.iter().find(|h| h.query == key) {
                crate::ops::STATS.lock().unwrap().image(true);
                return Arc::clone(&hit.images);
            }
            crate::ops::STATS.lock().unwrap().image(false);
            // A lookup with no remaining callers was cancelled before it finished.
            cache.pending.retain(|_, job| Arc::strong_count(job) > 1);
            if cache.pending.len() >= 16 && !cache.pending.contains_key(&key) {
                return Arc::from([]);
            }
            cache.pending.entry(key.clone()).or_default().clone()
        };
        // Only callers with the same normalized query wait for this result.
        // Cache hits bypass both the network and the limit on simultaneous requests.
        lookup
            .get_or_init(|| async {
                let _permit = self
                    .requests
                    .acquire()
                    .await
                    .expect("image semaphore stays open");
                let images: Arc<[Preview]> = fetch.await.into();
                let mut cache = self.cache.lock().await;
                cache.pending.remove(&key);
                if !images.is_empty() {
                    if cache.recent.len() >= 64 {
                        cache.recent.pop_front();
                    }
                    cache.recent.push_back(Hit {
                        id: rand::random(),
                        query: key,
                        expires: Instant::now() + Duration::from_secs(600),
                        images: Arc::clone(&images),
                    });
                }
                images
            })
            .await
            .clone()
    }
}

fn page(images: &[Preview], index: usize, query: &str, user: UserId, id: Option<u64>) -> Page {
    let embed = pick(images, index, query);
    let mut row = Vec::new();
    if let Some(image) = images.get(index) {
        if let Some(id) = id
            && images.len() > 1
        {
            let key = |position: usize| format!("image:{id}:{user}:{position}");
            row.push(
                CreateButton::new(key(index.saturating_sub(1)))
                    .label("Previous")
                    .disabled(index == 0),
            );
            row.push(
                CreateButton::new(key(index + 1))
                    .label("Next")
                    .disabled(index + 1 >= images.len()),
            );
        }
        // A link opens in the user's client. The bot never fetches arbitrary image hosts.
        if let Some(url) = &image.original
            && url.len() <= 512
        {
            row.push(CreateButton::new_link(url).label("Open original"));
        } else if image.page.len() <= 512 {
            row.push(CreateButton::new_link(&image.page).label("View source"));
        }
    }
    let buttons = if row.is_empty() {
        vec![]
    } else {
        vec![CreateActionRow::Buttons(row)]
    };
    Page { embed, buttons }
}

fn pick(images: &[Preview], index: usize, query: &str) -> CreateEmbed {
    let Some(image) = images.get(index) else {
        let reason = if images.is_empty() {
            "No preview available. Click the title to open the full search."
        } else {
            "There are fewer previews. Try a smaller number or open the full search."
        };
        return CreateEmbed::new()
            .title(format!("Search Google Images for {}", safe_text(query)))
            .url(google_link(query))
            .description(reason);
    };
    let title = safe_text(&image.title);
    CreateEmbed::new()
        .title(if title.is_empty() {
            "Untitled".into()
        } else {
            title
        })
        .url(&image.page)
        .image(&image.thumbnail)
        .description(format!(
            "{} {}/{} · [More on Google Images]({})",
            image.credit,
            index + 1,
            images.len(),
            google_link(query)
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::Pin,
        task::{Context, Waker},
    };
    use tokio::{sync::oneshot, time::timeout};

    #[test]
    fn excludes_mature_unmarked_and_malformed_results() {
        let mut image: Image =
            serde_json::from_str(r#"{"id":"12345678-1234-abcd-4321-123456789abc","mature":false}"#)
                .unwrap();
        assert!(image.suitable());
        image.mature = Some(true);
        assert!(!image.suitable());
        image.mature = None;
        assert!(!image.suitable());
        image.mature = Some(false);
        image.id = "../../not-an-id".into();
        assert!(!image.suitable());
    }

    const QUERY: &str = "jayson tatum ring";
    // Two styles of metadata quoting plus a broken card and a duplicate.
    const CARDS: &str = r#"
      <a class="iusc" m="malformed"></a>
      <a class="iusc" m="{&quot;purl&quot;:&quot;https://www.example.org/1&quot;,&quot;turl&quot;:&quot;https://tse2.mm.bing.net/th?id=test1&amp;pid=Api&quot;,&quot;t&quot;:&quot;Jayson Tatum&#39;s ring&quot;}"></a>
      <a class="iusc" m='{"purl":"https://example.org/dup","turl":"https://tse2.mm.bing.net/th?id=test1&pid=Api"}'></a>
      <a m='{"purl":"https://example.org/2","turl":"https://tse4.mm.bing.net/th/id/test2?pid=Api"}' class="result iusc"></a>"#;

    // Poll exactly once, so tests can hold a lookup open without timers or live providers.
    fn assert_pending(future: Pin<&mut impl Future>) {
        assert!(
            future
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }

    #[tokio::test]
    async fn slow_search_does_not_block_another_query_or_a_cached_hit() {
        let images = Images::default();
        let cached = images
            .lookup("cached", async { bing_previews(CARDS, QUERY) })
            .await;
        let (release, wait) = oneshot::channel();
        let mut slow = Box::pin(images.lookup("red fox", async {
            wait.await.unwrap();
            bing_previews(CARDS, QUERY)
        }));
        assert_pending(slow.as_mut());
        let mut duplicate = Box::pin(images.lookup(" Red  FOX ", async {
            panic!("duplicate provider request");
        }));
        assert_pending(duplicate.as_mut());

        let fresh = timeout(
            Duration::from_secs(1),
            images.lookup("different", async { bing_previews(CARDS, QUERY) }),
        )
        .await
        .expect("independent query blocked by another lookup");
        assert_eq!(fresh.len(), 2);
        let free = images.requests.available_permits();
        assert_eq!(free, MAX_PARALLEL_LOOKUPS - 1);
        let reserved = images.requests.acquire_many(free as u32).await.unwrap();
        let hit = timeout(
            Duration::from_secs(1),
            images.lookup("CACHED", async {
                panic!("cached search hit the provider");
            }),
        )
        .await
        .expect("cache hit waited for a free network slot");
        assert!(Arc::ptr_eq(&hit, &cached));
        drop(reserved);
        release.send(()).unwrap();
        let first = slow.await;
        assert!(Arc::ptr_eq(&first, &duplicate.await));
        assert!(images.cache.lock().await.pending.is_empty());
    }

    #[tokio::test]
    async fn cancelled_and_empty_lookups_can_be_retried() {
        let images = Images::default();
        let mut first = Box::pin(images.lookup(QUERY, std::future::pending()));
        assert_pending(first.as_mut());
        let mut waiting = Box::pin(images.lookup(QUERY, async { Vec::new() }));
        assert_pending(waiting.as_mut());
        drop(first);
        assert!(
            timeout(Duration::from_secs(1), waiting)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(images.requests.available_permits(), MAX_PARALLEL_LOOKUPS);
        assert!(images.cache.lock().await.recent.is_empty());

        let mut abandoned = Box::pin(images.lookup("abandoned", std::future::pending()));
        assert_pending(abandoned.as_mut());
        drop(abandoned);
        let result = images
            .lookup(QUERY, async { bing_previews(CARDS, QUERY) })
            .await;
        assert_eq!(result.len(), 2);
        assert!(images.cache.lock().await.pending.is_empty());
    }

    #[tokio::test]
    async fn cache_evicts_oldest_entries_and_refreshes_expired_results() {
        let images = Images::default();
        for n in 0..65 {
            images
                .lookup(&n.to_string(), async { bing_previews(CARDS, QUERY) })
                .await;
        }
        {
            let mut cache = images.cache.lock().await;
            assert_eq!(cache.recent.len(), 64);
            let oldest = cache.recent.front_mut().unwrap();
            assert_eq!(oldest.query, "1");
            oldest.expires = Instant::now();
        }
        assert!(images.lookup("1", async { Vec::new() }).await.is_empty());
        assert_eq!(images.cache.lock().await.recent.len(), 63);
    }

    #[tokio::test]
    async fn late_responses_cannot_shorten_another_requests_cooldown() {
        let images = Images::default();
        let now = Instant::now();
        let longer = now + Duration::from_secs(120);
        images.bing.extend(longer).await;
        images.bing.extend(now + Duration::from_secs(5)).await;
        assert_eq!(*images.bing.0.lock().await, Some(longer));
        assert!(images.bing.active().await);
        assert!(!images.openverse.active().await);
    }

    #[test]
    fn keyless_requests_preserve_the_query_and_filter_settings() {
        let client = Client::new();
        let query = "jayson tatum ring &adlt=off #2";
        for provider in [Provider::Bing, Provider::Openverse] {
            let request = provider.request(&client, query).build().unwrap();
            let pairs: std::collections::HashMap<_, _> = request.url().query_pairs().collect();
            assert_eq!(pairs["q"], query);
            assert!(!pairs.contains_key("api_key"));
            match provider {
                Provider::Bing => {
                    assert_eq!(request.url().host_str(), Some("www.bing.com"));
                    assert_eq!(pairs["adlt"], "strict");
                }
                Provider::Openverse => {
                    assert_eq!(request.url().host_str(), Some("api.openverse.org"));
                    assert_eq!(pairs["mature"], "false");
                }
            }
        }
        let url = Url::parse(&google_link(query)).unwrap();
        let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(params.len(), 3);
        assert_eq!(params["q"], query);
        assert_eq!(params["udm"], "2");
        assert_eq!(params["safe"], "active");
        assert_eq!(url.fragment(), None);
    }

    #[tokio::test]
    async fn tatum_query_gets_distinct_numbered_previews_and_a_google_link() {
        let images = Images::default();
        let cards = Provider::Bing.decode(CARDS.as_bytes(), QUERY);
        assert_eq!(cards.len(), 2);
        images.lookup(QUERY, async { cards }).await;
        let until = Instant::now() + Duration::from_secs(60);
        images.bing.extend(until).await;
        images.openverse.extend(until).await;
        let client = Client::new();
        for command in ["p!image jayson tatum ring", "p!i #2 Jayson   Tatum ring"] {
            let Some(porygon_z::Command::Image { query, index, .. }) =
                porygon_z::parse(command).unwrap()
            else {
                panic!()
            };
            let result = images
                .search(&client, &query, index, UserId::new(1))
                .await
                .embed;
            let json = serde_json::to_value(result).unwrap();
            let desc = json["description"].as_str().unwrap();
            assert!(desc.contains("Bing Images") && desc.contains(&google_link(&query)));
            if index == 0 {
                assert_eq!(json["title"], "Jayson Tatum's ring");
                assert_eq!(
                    json["image"]["url"],
                    "https://tse2.mm.bing.net/th?id=test1&pid=Api"
                );
            } else {
                assert_eq!(json["url"], "https://example.org/2");
                assert!(desc.contains("2/2"));
            }
        }
    }

    #[tokio::test]
    async fn unavailable_providers_give_direct_google_search() {
        let images = Images::default();
        let until = Instant::now() + Duration::from_secs(60);
        images.bing.extend(until).await;
        images.openverse.extend(until).await;
        let embed = images
            .search(&Client::new(), QUERY, 0, UserId::new(1))
            .await
            .embed;
        let json = serde_json::to_value(embed).unwrap();
        assert_eq!(
            json["url"],
            "https://www.google.com/search?udm=2&safe=active&q=jayson+tatum+ring"
        );
        assert!(json["title"].as_str().unwrap().contains(QUERY));
        assert!(json.get("image").is_none_or(|v| v.is_null()));
    }

    #[tokio::test]
    async fn navigation_is_private_to_requester_expires_and_uses_safe_originals() {
        let images = Images::default();
        images
            .lookup(QUERY, async { bing_previews(CARDS, QUERY) })
            .await;
        let owner = UserId::new(7);
        let id = images.cache.lock().await.recent[0].id;
        let key = format!("image:{id}:7:1");
        assert!(images.navigate(&key, UserId::new(8)).await.is_err());
        let next = images.navigate(&key, owner).await.unwrap();
        assert!(
            serde_json::json!(next.embed)["description"]
                .as_str()
                .unwrap()
                .contains("2/2")
        );
        assert!(!serde_json::json!(next.buttons).to_string().contains(QUERY));
        assert!(
            images
                .navigate(&format!("image:{id}:7:2"), owner)
                .await
                .is_err()
        );
        images.cache.lock().await.recent[0].expires = Instant::now();
        assert!(images.navigate(&key, owner).await.is_err());
        for (url, allow) in [
            ("https://example.org/plain.jpg", true),
            ("file:///private", false),
            ("https://localhost/private", false),
        ] {
            let mut entry: Image = serde_json::from_value(
                serde_json::json!({"id":"12345678-1234-abcd-4321-123456789abc","mature":false}),
            )
            .unwrap();
            entry.url = Some(url.into());
            let preview = entry.preview().unwrap();
            assert_eq!(preview.original.is_some(), allow);
        }
    }

    #[test]
    fn bing_skips_non_results_and_untrusted_thumbnails() {
        for (link, thumbnail) in [
            ("javascript:alert(1)", "https://tse1.mm.bing.net/th?id=test"),
            (
                "https://127.0.0.1/test",
                "https://tse1.mm.bing.net/th?id=test",
            ),
            (
                "https://example.org",
                "https://tse1.mm.bing.net.invalid/th?id=test",
            ),
            (
                "https://example.org",
                "https://tse1.mm.bing.net@example.org/test",
            ),
            ("https://example.org", "file:///test.jpg"),
        ] {
            let tag = format!(r#"<a class="iusc" m='{{"purl":"{link}","turl":"{thumbnail}"}}'>"#);
            assert!(bing_previews(&tag, QUERY).is_empty());
        }
        assert!(bing_previews("<html>Please try again later</html>", QUERY).is_empty());
        let json = br#"{"results":[{"id":"12345678-1234-abcd-4321-123456789abc","mature":false,"title":"Ring"}]}"#;
        let open = Provider::Openverse.decode(json, QUERY);
        let result = serde_json::to_value(pick(&open, 0, QUERY)).unwrap();
        assert!(
            result["description"]
                .as_str()
                .unwrap()
                .contains("Openverse")
        );
        assert_eq!(result["title"], "Ring");
    }
}
