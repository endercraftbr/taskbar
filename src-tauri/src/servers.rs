use crate::mcping;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ANSWER: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub address: String,
    #[serde(default = "yes")]
    pub on: bool,
}

fn yes() -> bool {
    true
}

impl Server {
    pub fn new(address: &str) -> Self {
        Self { address: address.to_string(), on: true }
    }
}

pub fn defaults() -> Vec<Server> {
    vec![Server::new("endercraft.com.br")]
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawServer {
    Full(Server),
    Address(String),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawServers {
    List(Vec<RawServer>),
    Other(serde::de::IgnoredAny),
}

pub fn lenient<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Server>, D::Error> {
    Ok(match RawServers::deserialize(deserializer)? {
        RawServers::List(list) => list
            .into_iter()
            .filter_map(|raw| match raw {
                RawServer::Full(server) => Some(server),
                RawServer::Address(address) => Some(Server::new(&address)),
                RawServer::Other(_) => None,
            })
            .collect(),
        RawServers::Other(_) => defaults(),
    })
}

fn web_url(address: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(address).ok().filter(|url| matches!(url.scheme(), "http" | "https"))
}

fn clean_address(address: &str) -> String {
    let address = address.trim();
    if web_url(address).is_some() { address.to_string() } else { address.trim_end_matches('/').to_lowercase() }
}

pub fn normalize(servers: &[Server]) -> Vec<Server> {
    let mut result: Vec<Server> = Vec::with_capacity(servers.len());
    for server in servers {
        let address = clean_address(&server.address);
        if !address.is_empty() && !result.iter().any(|known| known.address == address) {
            result.push(Server { address, on: server.on });
        }
    }
    result
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub online: u32,
    pub icon: Option<String>,
}

fn count(value: &serde_json::Value) -> Option<u32> {
    value.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn parse_web(text: &str, url: &reqwest::Url) -> Option<Answer> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let online = [Some(&value), value.get("online"), value.pointer("/players/online"), value.get("players")].into_iter().flatten().find_map(count)?;
    let icon = ["icon", "favicon"].iter().find_map(|key| value.get(key)?.as_str()).and_then(|icon| icon_address(icon, url));
    Some(Answer { online, icon })
}

fn icon_address(icon: &str, url: &reqwest::Url) -> Option<String> {
    if icon.starts_with("data:image/") {
        return Some(icon.to_string());
    }
    url.join(icon).ok().filter(|full| matches!(full.scheme(), "http" | "https")).map(String::from)
}

pub fn client() -> Option<reqwest::Client> {
    reqwest::Client::builder().tls_backend_native().timeout(TIMEOUT).user_agent("Taskbar").build().ok()
}

async fn ask_web(client: Option<&reqwest::Client>, url: reqwest::Url) -> anyhow::Result<Answer> {
    let client = client.ok_or_else(|| anyhow::anyhow!("no web client"))?;
    let mut response = client.get(url.clone()).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_ANSWER {
            anyhow::bail!("answer too large");
        }
    }
    parse_web(std::str::from_utf8(&body)?, &url).ok_or_else(|| anyhow::anyhow!("no player count"))
}

pub async fn ask(client: Option<&reqwest::Client>, address: &str) -> anyhow::Result<Answer> {
    if let Some(url) = web_url(address) {
        return ask_web(client, url).await;
    }
    let (online, icon) = mcping::ping_status(address, TIMEOUT).await?;
    Ok(Answer { online, icon })
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ServerStatus {
    pub address: String,
    pub online: Option<u32>,
    pub stale: bool,
    pub icon: Option<String>,
}

impl ServerStatus {
    fn after(self, answer: Option<Answer>) -> Self {
        match answer {
            Some(Answer { online, icon }) => Self { online: Some(online), stale: false, icon: icon.or(self.icon), address: self.address },
            None => Self { stale: true, ..self },
        }
    }
}

pub fn shown(previous: &[ServerStatus], servers: &[Server]) -> Vec<ServerStatus> {
    servers
        .iter()
        .filter(|server| server.on)
        .map(|server| {
            let known = previous.iter().find(|status| status.address == server.address).cloned();
            known.unwrap_or_else(|| ServerStatus { address: server.address.clone(), ..Default::default() })
        })
        .collect()
}

pub fn answered(previous: &[ServerStatus], address: &str, answer: Option<Answer>) -> Vec<ServerStatus> {
    let mut statuses = previous.to_vec();
    if let Some(status) = statuses.iter_mut().find(|status| status.address == address) {
        *status = std::mem::take(status).after(answer);
    }
    statuses
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> reqwest::Url {
        reqwest::Url::parse(text).unwrap()
    }

    fn online(text: &str) -> Option<u32> {
        parse_web(text, &url("https://a.com/online")).map(|answer| answer.online)
    }

    #[test]
    fn reads_the_number_in_every_shape() {
        assert_eq!(online(r#"{"online":57}"#), Some(57));
        assert_eq!(online(r#"{"players":{"online":57,"max":100}}"#), Some(57));
        assert_eq!(online(r#"{"players":57}"#), Some(57));
        assert_eq!(online(r#"{"online":true,"players":{"online":57}}"#), Some(57));
        assert_eq!(online("57"), Some(57));
        assert_eq!(online(r#"{"online":0}"#), Some(0));
    }

    #[test]
    fn refuses_what_has_no_number() {
        for text in [r#"{"ok":true}"#, r#"{"online":true}"#, r#"{"online":-1}"#, r#"{"online":99999999999}"#, "<html>", ""] {
            assert_eq!(online(text), None, "{text}");
        }
    }

    #[test]
    fn icons_may_be_relative_or_inside_the_answer() {
        let icon = |text: &str| parse_web(text, &url("https://a.com/x/online")).unwrap().icon;
        assert_eq!(icon(r#"{"online":1,"icon":"/p/icone.png"}"#).as_deref(), Some("https://a.com/p/icone.png"));
        assert_eq!(icon(r#"{"online":1,"favicon":"data:image/png;base64,AAAA"}"#).as_deref(), Some("data:image/png;base64,AAAA"));
        assert_eq!(icon(r#"{"online":1,"icon":"javascript:alert(1)"}"#), None);
        assert_eq!(icon(r#"{"online":1,"icon":"data:text/html,x"}"#), None);
        assert_eq!(icon(r#"{"online":1}"#), None);
    }

    #[test]
    fn normalize_cleans_and_drops_repeats() {
        let servers = [Server::new(" RedeScreen.com/ "), Server::new(""), Server { address: "redescreen.com".into(), on: false }, Server::new("https://A.com/Online/")];
        assert_eq!(normalize(&servers), vec![Server::new("redescreen.com"), Server::new("https://A.com/Online/")]);
    }

    #[test]
    fn an_answer_only_touches_its_server() {
        let blank = shown(&[], &[Server::new("redescreen.com"), Server::new("https://heroidle.com.br/online")]);
        assert_eq!(blank.len(), 2);
        assert!(blank.iter().all(|status| status.online.is_none() && !status.stale));
        let next = answered(&blank, "redescreen.com", Some(Answer { online: 334, icon: Some("a".into()) }));
        assert_eq!((next[0].online, next[0].icon.as_deref()), (Some(334), Some("a")));
        assert_eq!(next[1], blank[1]);
        assert_eq!(answered(&next, "gone.com", Some(Answer { online: 1, icon: None })), next);
    }

    #[test]
    fn a_silent_server_keeps_its_last_number_and_icon() {
        let first = answered(&shown(&[], &[Server::new("a")]), "a", Some(Answer { online: 5, icon: Some("i".into()) }));
        let silent = answered(&first, "a", None);
        assert_eq!(silent, vec![ServerStatus { address: "a".into(), online: Some(5), stale: true, icon: Some("i".into()) }]);
        let back = answered(&silent, "a", Some(Answer { online: 6, icon: None }));
        assert_eq!(back, vec![ServerStatus { address: "a".into(), online: Some(6), stale: false, icon: Some("i".into()) }]);
    }

    #[test]
    fn the_list_follows_the_settings() {
        let before = answered(&shown(&[], &[Server::new("redescreen.com")]), "redescreen.com", Some(Answer { online: 5, icon: None }));
        let servers = [Server::new("b"), Server::new("redescreen.com"), Server { address: "c".into(), on: false }];
        let after = shown(&before, &servers);
        assert_eq!(after.iter().map(|s| (s.address.as_str(), s.online)).collect::<Vec<_>>(), vec![("b", None), ("redescreen.com", Some(5))]);
    }

    #[tokio::test]
    async fn web_client_starts_and_a_closed_door_is_an_error() {
        let client = client();
        assert!(client.is_some());
        assert!(ask(client.as_ref(), "http://127.0.0.1:9/online").await.is_err());
    }

    #[tokio::test]
    #[ignore]
    async fn live_default_servers() {
        let client = client();
        for server in defaults() {
            let answer = ask(client.as_ref(), &server.address).await.unwrap();
            println!("{} online={} icon={}", server.address, answer.online, answer.icon.is_some());
            assert!(answer.icon.is_some());
        }
    }
}
