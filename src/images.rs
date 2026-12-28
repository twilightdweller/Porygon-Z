use porygon_z::safe_text;
use reqwest::{Client, RequestBuilder, StatusCode, Url, header::RETRY_AFTER};
use serde::Deserialize;
use serenity::all::CreateEmbed;
use std::{collections::VecDeque, time::Duration};
use tokio::{sync::Mutex, time::Instant};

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

impl Provider {
    fn request(self, client: &Client, query: &str) -> RequestBuilder {
        match self {
            Self::Bing => client.get("https://www.bing.com/images/async").query(&[
                ("q", query),
                ("mmasync", "1"),
                ("first", "1"),
                ("count", "20"),
                ("adlt", "strict"),
                ("setlang", "en"),
                ("cc", "US"),
            ]),
            Self::Openverse => client.get("https://api.openverse.org/v1/images/").query(&[
                ("q", query),
                ("page_size", "10"),
                ("mature", "false"),
            ]),
        }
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
        cooldown: &mut Option<Instant>,
    ) -> Option<Vec<Preview>> {
        if cooldown.is_some_and(|until| until > Instant::now()) {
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
                *cooldown = Some(Instant::now() + Duration::from_secs(seconds.into()));
            }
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

struct Hit {
    query: String,
    expires: Instant,
    images: Vec<Preview>,
}

#[derive(Default)]
struct Cache {
    recent: VecDeque<Hit>,
    bing_until: Option<Instant>,
    openverse_until: Option<Instant>,
}

#[derive(Default)]
pub struct Images(Mutex<Cache>);

impl Images {
    pub async fn search(&self, client: &Client, query: &str, index: usize) -> CreateEmbed {
        let key = query
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        // Serialize only image lookups. A numbered request can reuse the same
        // ordering, even when the provider has gone into cooldown.
        let mut cache = self.0.lock().await;
        let now = Instant::now();
        cache.recent.retain(|h| h.expires > now);
        if let Some(hit) = cache.recent.iter().find(|h| h.query == key) {
            return pick(&hit.images, index, query);
        }
        let mut images = Provider::Bing
            .fetch(client, query, &mut cache.bing_until)
            .await
            .unwrap_or_default();
        if images.is_empty() {
            images = Provider::Openverse
                .fetch(client, query, &mut cache.openverse_until)
                .await
                .unwrap_or_default();
        }
        let result = pick(&images, index, query);
        if !images.is_empty() {
            if cache.recent.len() >= 64 {
                cache.recent.pop_front();
            }
            cache.recent.push_back(Hit {
                query: key,
                expires: Instant::now() + Duration::from_secs(600),
                images,
            });
        }
        result
    }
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
        let mut cache = images.0.lock().await;
        cache.bing_until = Some(Instant::now() + Duration::from_secs(60));
        cache.openverse_until = cache.bing_until;
        cache.recent.push_back(Hit {
            query: QUERY.into(),
            expires: Instant::now() + Duration::from_secs(600),
            images: cards,
        });
        drop(cache);
        let client = Client::new();
        for command in ["p!image jayson tatum ring", "p!i #2 Jayson   Tatum ring"] {
            let Some(porygon_z::Command::Image { query, index }) =
                porygon_z::parse(command).unwrap()
            else {
                panic!()
            };
            let result = images.search(&client, &query, index).await;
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
        let mut cache = images.0.lock().await;
        cache.bing_until = Some(Instant::now() + Duration::from_secs(60));
        cache.openverse_until = cache.bing_until;
        drop(cache);
        let embed = images.search(&Client::new(), QUERY, 0).await;
        let json = serde_json::to_value(embed).unwrap();
        assert_eq!(
            json["url"],
            "https://www.google.com/search?udm=2&safe=active&q=jayson+tatum+ring"
        );
        assert!(json["title"].as_str().unwrap().contains(QUERY));
        assert!(json.get("image").is_none_or(|v| v.is_null()));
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
