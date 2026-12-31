//! English Pokémon TCG cards. Only contact TCGdex and only send data needed for a lookup.
use crate::images::{Cooldown, Page};
use porygon_z::safe_text;
use reqwest::{Client, RequestBuilder, StatusCode, Url, header::RETRY_AFTER};
use serde::Deserialize;
use serde_json::Value;
use serenity::all::{CreateActionRow, CreateButton, CreateEmbed, CreateEmbedFooter, UserId};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OnceCell, Semaphore},
    time::Instant,
};

const API: &str = "https://api.tcgdex.net/v2/en/cards";
const EXPIRED: &str = "Those results expired. Run /card again.";
const UNAVAILABLE: &str = "TCGdex is unavailable. Try again shortly.";
const MAX_BODY: usize = 256 * 1024;
const CACHE_LIMIT: usize = 32;

#[derive(Deserialize)]
struct Card {
    id: String,
    name: String,
    image: Option<String>,
    #[serde(skip)]
    details: OnceCell<String>,
}

struct Search {
    key: String,
    id: u64,
    expires: Instant,
    results: OnceCell<Vec<Card>>,
}

pub struct Cards {
    recent: Mutex<VecDeque<Arc<Search>>>,
    requests: Semaphore,
    cooldown: Cooldown,
}

impl Default for Cards {
    fn default() -> Self {
        Self {
            recent: Mutex::default(),
            requests: Semaphore::new(3),
            cooldown: Cooldown::default(),
        }
    }
}

fn identifier(part: &str) -> bool {
    !part.is_empty()
        && part.len() <= 64
        && part.as_bytes()[0].is_ascii_alphanumeric()
        && part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

fn artwork(raw: &str) -> Option<String> {
    let path = raw.strip_prefix("https://assets.tcgdex.net/en/")?;
    (path.split('/').count() == 3 && path.split('/').all(identifier))
        .then(|| format!("{raw}/high.webp"))
}

fn list_url(query: &str) -> Url {
    // A collector number distinguishes e.g. base1-4 from a hyphenated name like Porygon-Z.
    let by_id = identifier(query)
        && query.rsplit_once('-').is_some_and(|(set, number)| {
            !set.is_empty() && number.bytes().any(|b| b.is_ascii_digit())
        });
    let (field, value) = if by_id {
        ("id", format!("eq:{query}"))
    } else {
        ("name", format!("like:{query}"))
    };
    Url::parse_with_params(
        API,
        [
            (field, value.as_str()),
            ("pagination:page", "1"),
            ("pagination:itemsPerPage", "100"),
        ],
    )
    .expect("fixed TCGdex endpoint")
}

fn parse_cards(body: &[u8], key: &str) -> Result<Vec<Card>, &'static str> {
    let mut cards: Vec<Card> = serde_json::from_slice(body).map_err(|_| UNAVAILABLE)?;
    cards.truncate(100);
    cards.retain_mut(|card| {
        card.name = safe_text(&card.name);
        card.image = card.image.as_deref().and_then(artwork);
        identifier(&card.id) && !card.name.is_empty()
    });
    cards.sort_by_key(|c| (c.image.is_none(), c.name.to_lowercase() != key));
    Ok(cards)
}

fn details(body: &[u8], id: &str) -> Result<String, &'static str> {
    let value: Value = serde_json::from_slice(body).map_err(|_| UNAVAILABLE)?;
    if value["id"].as_str() != Some(id) {
        return Err(UNAVAILABLE);
    }
    let mut lines = Vec::new();
    if let Some(set) = value["set"]["name"].as_str() {
        let mut name = safe_text(set);
        if let Some(number) = value["localId"].as_str() {
            name.push_str(&format!("  #{}", safe_text(number)));
            if let Some(total) = value["set"]["cardCount"]["official"]
                .as_u64()
                .filter(|n| *n > 0)
            {
                name.push_str(&format!("/{total}"));
            }
        }
        lines.push(name);
    }
    let mut stats = Vec::new();
    if let Some(types) = value["types"].as_array() {
        stats.extend(
            types
                .iter()
                .take(3)
                .filter_map(Value::as_str)
                .map(safe_text),
        );
    } else if let Some(category) = value["category"].as_str() {
        stats.push(safe_text(category));
    }
    if let Some(hp) = value["hp"].as_u64() {
        stats.push(format!("{hp} HP"));
    }
    if let Some(rarity) = value["rarity"].as_str() {
        stats.push(safe_text(rarity));
    }
    if !stats.is_empty() {
        lines.push(stats.join("  ·  "));
    }
    if let Some(artist) = value["illustrator"].as_str() {
        lines.push(format!("Illustrated by {}", safe_text(artist)));
    }
    Ok(lines.join("\n"))
}

pub struct Selection {
    search: Arc<Search>,
    index: usize,
    user: UserId,
}

impl Cards {
    async fn fetch(&self, request: RequestBuilder) -> Result<Vec<u8>, &'static str> {
        let _permit = self
            .requests
            .try_acquire()
            .map_err(|_| "Card search is busy. Try again shortly.")?;
        if self.cooldown.active().await {
            return Err(UNAVAILABLE);
        }
        let mut response = request
            .timeout(Duration::from_secs(7))
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        if matches!(
            response.status(),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        ) {
            let seconds = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(60)
                .max(1);
            self.cooldown
                .extend(Instant::now() + Duration::from_secs(seconds.into()))
                .await;
        }
        if !response.status().is_success() {
            return Err(UNAVAILABLE);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(UNAVAILABLE);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    async fn entry(&self, query: &str) -> Arc<Search> {
        let key = query
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let mut recent = self.recent.lock().await;
        let now = Instant::now();
        recent.retain(|s| s.expires > now);
        if let Some(s) = recent.iter().find(|s| s.key == key) {
            return s.clone();
        }
        let search = Arc::new(Search {
            key,
            id: rand::random(),
            expires: now + Duration::from_secs(600),
            results: OnceCell::new(),
        });
        if recent.len() >= CACHE_LIMIT {
            recent.pop_front();
        }
        recent.push_back(search.clone());
        search
    }

    pub async fn search(
        &self,
        client: &Client,
        query: &str,
        index: usize,
        user: UserId,
    ) -> Result<Page, &'static str> {
        let search = self.entry(query).await;
        let cards = search
            .results
            .get_or_try_init(|| async {
                let body = self.fetch(client.get(list_url(query))).await?;
                parse_cards(&body, &search.key)
            })
            .await?;
        if cards.is_empty() {
            return Err("No English cards found. Try a name or TCGdex ID like base1-4.");
        }
        if index >= cards.len() {
            return Err("There are fewer matches. Try a lower result number.");
        }
        Ok(self
            .page(
                client,
                Selection {
                    search,
                    index,
                    user,
                },
            )
            .await)
    }

    pub async fn select(&self, key: &str, user: UserId) -> Result<Selection, &'static str> {
        let mut parts = key.split(':');
        if parts.next() != Some("card") {
            return Err(EXPIRED);
        }
        let id: u64 = parts.next().and_then(|s| s.parse().ok()).ok_or(EXPIRED)?;
        if parts.next().and_then(|s| s.parse::<u64>().ok()) != Some(user.get()) {
            return Err("Only the person who searched can browse these cards.");
        }
        let index: usize = parts.next().and_then(|s| s.parse().ok()).ok_or(EXPIRED)?;
        let recent = self.recent.lock().await;
        let search = recent
            .iter()
            .find(|s| s.id == id && s.expires > Instant::now())
            .ok_or(EXPIRED)?;
        if parts.next().is_some() || search.results.get().is_none_or(|rows| index >= rows.len()) {
            return Err(EXPIRED);
        }
        Ok(Selection {
            search: search.clone(),
            index,
            user,
        })
    }

    pub async fn page(&self, client: &Client, selected: Selection) -> Page {
        let Selection {
            search,
            index,
            user,
        } = selected;
        let cards = search.results.get().expect("validated search");
        let card = &cards[index];
        let info = card
            .details
            .get_or_try_init(|| async {
                let body = self.fetch(client.get(format!("{API}/{}", card.id))).await?;
                details(&body, &card.id)
            })
            .await;
        let mut embed = CreateEmbed::new()
            .title(&card.name)
            .colour(0x3586c6)
            .description(
                info.map(String::as_str)
                    .unwrap_or("Card details temporarily unavailable."),
            )
            .footer(CreateEmbedFooter::new(format!(
                "TCGdex  ·  {}  ·  {} of {}",
                card.id,
                index + 1,
                cards.len()
            )));
        let mut row = Vec::new();
        if cards.len() > 1 {
            let button = |i| CreateButton::new(format!("card:{}:{user}:{i}", search.id));
            row.push(
                button(index.saturating_sub(1))
                    .label("Previous")
                    .disabled(index == 0),
            );
            row.push(
                button(index + 1)
                    .label("Next")
                    .disabled(index + 1 == cards.len()),
            );
        }
        if let Some(image) = &card.image {
            embed = embed.image(image);
            row.push(CreateButton::new_link(image).label("Full size"));
        }
        Page {
            embed,
            buttons: if row.is_empty() {
                vec![]
            } else {
                vec![CreateActionRow::Buttons(row)]
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SAMPLE: &[u8] = br#"[
      {"id":"x-1","name":"Porygon-Z G","image":"https://assets.tcgdex.net/en/pl/pl4/26"},
      {"id":"y-2","name":"Porygon-Z"},
      {"id":"dp4-6","name":"Porygon-Z","image":"https://assets.tcgdex.net/en/dp/dp4/6"},
      {"id":"../path","name":"Discard"}
    ]"#;
    const INFO:&[u8]= br#"{"id":"dp4-6","localId":"6","types":["Colorless"],"hp":110,"illustrator":"Artist","set":{"name":"Great Encounters","cardCount":{"official":106}},"rarity":"Rare Holo"}"#;

    #[test]
    fn name_and_id_filters_are_encoded_and_only_tcgdex_artwork_is_used() {
        for (query, key, term) in [
            ("Porygon-Z", "name", "like:Porygon-Z"),
            ("base1-4", "id", "eq:base1-4"),
            ("sv03.5-151", "id", "eq:sv03.5-151"),
            ("A&B=2", "name", "like:A&B=2"),
        ] {
            let url = list_url(query);
            assert_eq!(url.host_str(), Some("api.tcgdex.net"));
            let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
            assert_eq!(pairs[key], term);
            assert_eq!(pairs.len(), 3);
        }
        for url in [
            "https://assets.tcgdex.net.invalid/en/dp/dp4/6",
            "https://assets.tcgdex.net/en/dp/../6",
            "https://assets.tcgdex.net/en/dp/dp4/6?x=5",
            "http://localhost/6",
        ] {
            assert!(artwork(url).is_none());
        }
        assert!(details(INFO, "another-id").is_err());
    }

    #[tokio::test]
    async fn cached_results_prioritize_artwork_and_buttons_belong_to_the_requester() {
        let cards = Cards::default();
        let search = cards.entry("Porygon-Z").await;
        let results = parse_cards(SAMPLE, &search.key).unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].id, "dp4-6");
        let _ = results[0].details.set(details(INFO, "dp4-6").unwrap());
        assert!(search.results.set(results).is_ok());
        cards
            .cooldown
            .extend(Instant::now() + Duration::from_secs(60))
            .await;
        let user = UserId::new(31);
        let client = Client::new();
        let page = cards.search(&client, " porygon-Z ", 0, user).await.unwrap();
        let embed = json!(page.embed);
        assert!(
            embed["description"]
                .as_str()
                .unwrap()
                .contains("Great Encounters  #6/106")
        );
        assert!(embed["description"].as_str().unwrap().contains("110 HP"));
        assert_eq!(
            embed["image"]["url"],
            "https://assets.tcgdex.net/en/dp/dp4/6/high.webp"
        );
        let row = json!(page.buttons);
        let next = row[0]["components"][1]["custom_id"].as_str().unwrap();
        assert!(cards.select(next, UserId::new(2)).await.is_err());
        let selected = cards.select(next, user).await.unwrap();
        assert_eq!(selected.index, 1);
        let page = cards.page(&client, selected).await;
        assert_eq!(json!(page.embed)["title"], "Porygon-Z G");
        assert!(cards.select(&format!("{next}:extra"), user).await.is_err());
        assert!(cards.search(&client, "Porygon-Z", 3, user).await.is_err());
        for i in 0..CACHE_LIMIT {
            cards.entry(&i.to_string()).await;
        }
        assert!(cards.select(next, user).await.is_err());
        assert_eq!(cards.recent.lock().await.len(), CACHE_LIMIT);
    }

    #[test]
    fn card_prefix_and_arguments_are_bounded() {
        assert_eq!(
            porygon_z::parse("p!tcg #2 Pikachu"),
            Ok(Some(porygon_z::Command::Card {
                query: "Pikachu".into(),
                index: 1
            }))
        );
        for q in [
            "p!card",
            "p!card #101 test",
            "p!card #0 A",
            "p!card https://example.org",
            "p!card test|all",
            "p!card *",
        ] {
            assert!(porygon_z::parse(q).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "optional live TCGdex smoke test, excluded from offline media CI"]
    async fn tcgdex_live() {
        let cards = Cards::default();
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Porygon-Z/0.5.1 (Discord card search)")
            .build()
            .unwrap();
        let user = UserId::new(1);
        for (query, title) in [("base1-4", "Charizard"), ("Porygon-Z", "Porygon-Z")] {
            let page = cards.search(&client, query, 0, user).await.unwrap();
            let embed = json!(page.embed);
            assert_eq!(embed["title"], title);
            assert!(embed["description"].as_str().unwrap().contains("HP"));
            assert!(
                embed["image"]["url"]
                    .as_str()
                    .unwrap()
                    .ends_with("/high.webp")
            );
            if query == "Porygon-Z" {
                let buttons = json!(page.buttons);
                let next = buttons[0]["components"][1]["custom_id"].as_str().unwrap();
                let second = cards
                    .page(&client, cards.select(next, user).await.unwrap())
                    .await;
                assert!(
                    json!(second.embed)["footer"]["text"]
                        .as_str()
                        .unwrap()
                        .contains("2 of ")
                );
            }
        }
    }
}
