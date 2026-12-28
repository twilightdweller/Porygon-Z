use crate::discord;
use serenity::{
    all::{CurrentApplicationInfo, GuildId, Http, UserId},
    http::GuildPagination,
};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{sync::RwLock, time::timeout};

const STORE_ERROR: &str = "Cannot read or save the server whitelist. Check the data directory.";
const USAGE: &str = "DM me p!whitelist followed by a Discord invite or server/channel link.";

pub struct Access {
    owner: UserId,
    path: PathBuf,
    servers: RwLock<BTreeSet<GuildId>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Route<'a> {
    Ignore,
    Server(GuildId),
    Approve(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
enum Target<'a> {
    Server(GuildId),
    Invite(&'a str),
}

// Only an invite code goes to Discord's API. Never fetch a URL supplied in a DM.
fn target(input: &str) -> Option<Target<'_>> {
    let link = input
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(input);
    if link.len() > 512 || link.chars().any(char::is_whitespace) {
        return None;
    }
    let link = link.split(['?', '#']).next()?.trim_end_matches('/');
    let link = link.strip_prefix("https://").unwrap_or(link);
    let (host, path) = link.split_once('/')?;
    let code = match host {
        "discord.gg" | "www.discord.gg" => path,
        "discord.com" | "www.discord.com" | "canary.discord.com" | "ptb.discord.com" => {
            if let Some(ids) = path.strip_prefix("channels/") {
                let valid = |s: &str| {
                    (15..=20).contains(&s.len())
                        && s.as_bytes()[0] != b'0'
                        && s.bytes().all(|b| b.is_ascii_digit())
                        && s.parse::<u64>().is_ok()
                };
                let mut parts = ids.split('/');
                let guild = parts.next()?;
                if !valid(guild) || parts.clone().count() > 2 || !parts.all(valid) {
                    return None;
                }
                return Some(Target::Server(guild.parse().ok()?));
            }
            path.strip_prefix("invite/")?
        }
        _ => return None,
    };
    if code.is_empty()
        || code.len() > 100
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(Target::Invite(code))
}

fn load(path: &Path) -> io::Result<Option<BTreeSet<GuildId>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

// A single bot instance owns this directory. Replace the entire file atomically,
// and only acknowledge a new approval after the write succeeds.
fn save(path: &Path, ids: &BTreeSet<GuildId>) -> io::Result<()> {
    let temp = path.with_extension("tmp");
    let mut file = fs::File::create(&temp)?;
    serde_json::to_writer(&mut file, ids)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    fs::rename(temp, path)?;
    #[cfg(unix)]
    fs::File::open(path.parent().expect("whitelist directory"))?.sync_all()?;
    Ok(())
}

async fn private_snapshot(api: &Http) -> Result<BTreeSet<GuildId>, &'static str> {
    let mut ids = BTreeSet::new();
    let mut cursor = None;
    loop {
        let page = timeout(Duration::from_secs(20), api.get_guilds(cursor, Some(200)))
            .await
            .map_err(|_| "Discord server lookup timed out.")?
            .map_err(discord::reason)?;
        let len = page.len();
        let before = ids.len();
        ids.extend(page.into_iter().map(|g| g.id));
        if len < 200 {
            return Ok(ids);
        }
        if before == ids.len() {
            return Err("Discord did not return the next page of servers.");
        }
        cursor = ids.last().copied().map(GuildPagination::After);
    }
}

impl Access {
    pub async fn open(
        api: &Http,
        app: CurrentApplicationInfo,
        seed: bool,
    ) -> Result<Self, &'static str> {
        // A team application has a synthetic owner account. Its actual owner
        // is the user identified by the team's owner_user_id.
        let owner = match app.team {
            Some(team) => team.owner_user_id,
            None => {
                app.owner
                    .ok_or("Discord did not identify the application owner.")?
                    .id
            }
        };
        let dir = env::var_os("PORYGON_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".porygon-z"));
        fs::create_dir_all(&dir).map_err(|_| STORE_ERROR)?;
        let path = dir.join(format!("whitelist-{}.json", app.id));
        Self::initialize(api, path, owner, seed, app.bot_public).await
    }

    async fn initialize(
        api: &Http,
        path: PathBuf,
        owner: UserId,
        seed: bool,
        public: bool,
    ) -> Result<Self, &'static str> {
        let servers = match load(&path).map_err(|_| STORE_ERROR)? {
            Some(saved) => saved,
            None => {
                let initial = if seed {
                    if public {
                        return Err("Cannot import existing servers once the bot is public.");
                    }
                    let ids = private_snapshot(api).await?;
                    println!(
                        "Imported {} existing servers from the private bot.",
                        ids.len()
                    );
                    ids
                } else {
                    BTreeSet::new()
                };
                save(&path, &initial).map_err(|_| STORE_ERROR)?;
                initial
            }
        };
        println!(
            "Server whitelist active. Approved servers: {}. Owner-only DMs enabled.",
            servers.len()
        );
        Ok(Self {
            owner,
            path,
            servers: RwLock::new(servers),
        })
    }

    // Both message commands and interactions must pass this check before execution.
    pub async fn approved_server(&self, guild: Option<GuildId>) -> Option<GuildId> {
        let id = guild?;
        self.servers.read().await.contains(&id).then_some(id)
    }

    pub async fn route<'a>(
        &self,
        guild: Option<GuildId>,
        author: UserId,
        text: &'a str,
    ) -> Route<'a> {
        if !text.starts_with("p!") {
            return Route::Ignore;
        }
        let (cmd, link) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        if cmd == "p!whitelist" {
            return if guild.is_none() && author == self.owner {
                Route::Approve(link.trim())
            } else {
                Route::Ignore
            };
        }
        self.approved_server(guild)
            .await
            .map_or(Route::Ignore, Route::Server)
    }

    async fn insert(&self, guild: GuildId) -> Result<bool, &'static str> {
        let mut live = self.servers.write().await;
        if live.contains(&guild) {
            return Ok(false);
        }
        let path = self.path.clone();
        let mut next = live.clone();
        next.insert(guild);
        *live = tokio::task::spawn_blocking(move || save(&path, &next).map(|()| next))
            .await
            .map_err(|_| STORE_ERROR)?
            .map_err(|_| STORE_ERROR)?;
        Ok(true)
    }

    pub async fn approve(&self, api: &Http, link: &str) -> String {
        let guild = match target(link) {
            Some(Target::Server(id)) => id,
            Some(Target::Invite(code)) => {
                let found = timeout(
                    Duration::from_secs(15),
                    api.get_invite(code, false, false, None),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|invite| invite.guild);
                let Some(guild) = found else {
                    return "I couldn't resolve that invite. Send a valid server invite or channel link.".into();
                };
                guild.id
            }
            None => return USAGE.into(),
        };
        match self.insert(guild).await {
            Ok(true) => format!(
                "Approved server {guild}. Commands are enabled wherever I'm installed in that server."
            ),
            Ok(false) => format!("Server {guild} is already approved."),
            Err(_) => {
                "I couldn't save this approval. No new access was granted. Check storage and retry."
                    .into()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: GuildId = GuildId::new(123456789012345678);
    const SECOND: GuildId = GuildId::new(987654321012345678);
    const OWNER: UserId = UserId::new(111);
    const MEMBER: UserId = UserId::new(222);
    const LINK: &str = "https://discord.com/channels/123456789012345678/123456789012345679";

    fn location(case: &str) -> PathBuf {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        env::temp_dir().join(format!(
            "pz-{}-{}-{case}.json",
            std::process::id(),
            time.as_nanos()
        ))
    }

    #[test]
    fn parses_server_channel_message_and_invite_links() {
        for link in [
            LINK,
            &format!("{LINK}/123456789012345680"),
            "https://discord.com/channels/123456789012345678/",
        ] {
            assert_eq!(target(link), Some(Target::Server(FIRST)));
        }
        for link in [
            "https://discord.gg/Ab-C_1",
            "discord.gg/Ab-C_1?event=123",
            "<https://discord.com/invite/Ab-C_1/>",
        ] {
            assert_eq!(target(link), Some(Target::Invite("Ab-C_1")));
        }
    }

    #[test]
    fn rejects_non_discord_and_ambiguous_targets() {
        for link in [
            "",
            "discord.gg/",
            "https://discord.gg.example.com/x",
            "discord.gg/test xyz",
            "https://discord.com@somewhere.test/invite/a",
            "https://discord.com/channels/@me/1",
            "discord.com/channels/000000000000000000",
            "discord.com/channels/99999999999999999999",
            "discord.com/channels/123456789012345678/no",
            "discord.gg/..",
            "discord.gg/a%2Fb",
            "https://elsewhere.test/discord.gg/abc",
            "https://discord.com/invite/aa/bb",
        ] {
            assert_eq!(target(link), None, "{link}");
        }
    }

    #[tokio::test]
    async fn only_owner_dms_approve_and_all_commands_are_gated() {
        let api = Http::new("test");
        let path = location("routing");
        let access = Access::initialize(&api, path.clone(), OWNER, false, true)
            .await
            .unwrap();
        let request = format!("p!whitelist {LINK}");
        assert_eq!(access.approved_server(None).await, None);
        assert_eq!(access.approved_server(Some(FIRST)).await, None);
        assert_eq!(access.route(None, MEMBER, &request).await, Route::Ignore);
        assert_eq!(access.route(None, OWNER, "p!help").await, Route::Ignore);
        assert_eq!(
            access.route(None, OWNER, "p!whitelist-other foo").await,
            Route::Ignore
        );
        assert_eq!(
            access.route(Some(FIRST), OWNER, &request).await,
            Route::Ignore
        );
        let commands = [
            "p!help",
            "p!ping",
            "p!image cat",
            "p!local",
            "p!test",
            "p!play song",
            "p!q",
            "p!stop",
            "p!skip",
            "p!pause",
            "p!resume",
            "p!now",
            "p!bogus",
            "p!image",
        ];
        for cmd in commands {
            assert_eq!(access.route(Some(FIRST), OWNER, cmd).await, Route::Ignore);
            assert_eq!(access.route(Some(FIRST), MEMBER, cmd).await, Route::Ignore);
        }
        let Route::Approve(link) = access.route(None, OWNER, &request).await else {
            panic!("owner DM rejected")
        };
        assert!(
            access
                .approve(&api, link)
                .await
                .starts_with("Approved server")
        );
        assert!(
            access
                .approve(&api, link)
                .await
                .contains("already approved")
        );
        assert_eq!(
            access.route(Some(FIRST), OWNER, &request).await,
            Route::Ignore
        );
        for cmd in commands {
            assert_eq!(
                access.route(Some(FIRST), MEMBER, cmd).await,
                Route::Server(FIRST)
            );
            assert_eq!(access.route(Some(SECOND), MEMBER, cmd).await, Route::Ignore);
        }
        assert_eq!(access.approved_server(Some(FIRST)).await, Some(FIRST));
        assert_eq!(access.approved_server(Some(SECOND)).await, None);
        let restored = Access::initialize(&api, path.clone(), OWNER, true, true)
            .await
            .unwrap();
        assert_eq!(
            restored.route(Some(FIRST), MEMBER, "p!ping").await,
            Route::Server(FIRST)
        );
        assert_eq!(
            restored.route(Some(SECOND), MEMBER, "p!ping").await,
            Route::Ignore
        );
        assert_eq!(load(&path).unwrap().unwrap(), BTreeSet::from([FIRST]));
        fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn slash_interactions_require_the_same_server_approval_and_channel_access() {
        use serenity::all::{Interaction, Permissions};
        let api = Http::new("test");
        let path = location("slash");
        let access = Access::initialize(&api, path.clone(), OWNER, false, true)
            .await
            .unwrap();
        let event: Interaction = serde_json::from_value(serde_json::json!({
            "type":2, "id":"123", "application_id":"456", "guild_id":FIRST,
            "channel_id":"987", "context":0, "version":1, "locale":"en-US",
            "member":{"user":{"id":MEMBER,"username":"tester","discriminator":"0","avatar":null},
                      "roles":[],"deaf":false,"mute":false,"flags":0},
            "token":"fixture","attachment_size_limit":10485760,"entitlements":[],
            "app_permissions":"3165184",
            "data":{"id":"111","name":"image","type":1,
                    "options":[{"type":3,"name":"query","value":"fox"}]}
        }))
        .unwrap();
        let Interaction::Command(mut request) = event else {
            panic!("wrong event")
        };
        assert_eq!(request.user.id, MEMBER);
        assert!(crate::slash::authorize(&access, &request).await.is_err());
        access.insert(FIRST).await.unwrap();
        assert_eq!(
            crate::slash::authorize(&access, &request).await,
            Ok((
                FIRST,
                porygon_z::Command::Image {
                    query: "fox".into(),
                    index: 0
                }
            ))
        );
        request.app_permissions = Some(Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES);
        assert!(crate::slash::authorize(&access, &request).await.is_err());
        request.data.name = "ping".into();
        request.data.options.clear();
        assert_eq!(
            crate::slash::authorize(&access, &request).await,
            Ok((FIRST, porygon_z::Command::Ping))
        );
        request.guild_id = Some(SECOND);
        assert!(crate::slash::authorize(&access, &request).await.is_err());
        request.guild_id = None;
        assert!(crate::slash::authorize(&access, &request).await.is_err());
        fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn refuses_public_import_and_never_replaces_a_broken_store() {
        let path = location("guard");
        let api = Http::new("test");
        assert!(
            Access::initialize(&api, path.clone(), OWNER, true, true)
                .await
                .is_err()
        );
        assert!(!path.exists());
        fs::write(&path, b"malformed").unwrap();
        assert!(
            Access::initialize(&api, path.clone(), OWNER, true, false)
                .await
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"malformed");
        fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn concurrent_updates_persist_and_failed_writes_grant_nothing() {
        let api = Http::new("test");
        let path = location("store");
        let mut access = Access::initialize(&api, path.clone(), OWNER, false, true)
            .await
            .unwrap();
        let (a, b) = tokio::join!(access.insert(FIRST), access.insert(SECOND));
        assert_eq!((a, b), (Ok(true), Ok(true)));
        assert_eq!(
            load(&path).unwrap().unwrap(),
            BTreeSet::from([FIRST, SECOND])
        );
        access.path = path.join("not-a-directory.json");
        let third = GuildId::new(333);
        assert!(access.insert(third).await.is_err());
        assert_eq!(
            access.route(Some(third), MEMBER, "p!ping").await,
            Route::Ignore
        );
        fs::remove_file(path).unwrap();
    }
}
