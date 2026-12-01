//! api-v2 client: auth header, client_id injection, retries, paging (port of CoreKit
//! `Networking/SCClient.swift`, `PageDTO` from `DTO.swift`), and the track read from
//! `Catalog.swift`.
//!
//! Retry policy, as in Swift: 5xx and transport errors get 2 retries with exponential
//! backoff (0.4 s, 0.8 s); 429 has its own patient budget (Retry-After or 2, 4, 8, 16 s,
//! capped at 45 s, 5 hits); DataDome answers are never retried. On a 401/403 that isn't
//! bot protection the client_id is assumed stale and re-scraped once per client (the
//! Swift app scrapes at bootstrap; doing it on demand covers rotation mid-session),
//! then a 401 on an authenticated request goes to the unauthorized handler (Swift's
//! `setUnauthorizedHandler`: the session store refreshes the token) and is retried once.
//!
//! Hosts are configurable (`with_base_url`, `with_web_base`) so tests can point the
//! whole client at a loopback mock server.

use std::io::Read;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::Value;

use crate::error::{Error, Result};
use crate::model::Track;

pub const API_V2: &str = "https://api-v2.soundcloud.com/";

/// The official api (api.soundcloud.com): what the registered app's token opens. The
/// web's api-v2 refuses it (403), so an account that has this connection and no
/// soundcloud.com session reads its own library here.
pub const OFFICIAL_API: &str = "https://api.soundcloud.com/";
/// SoundCloud's GraphQL gateway (comment reactions and other newer features).
pub const GRAPHQL: &str = "https://graph.soundcloud.com/graphql";
/// Where the client_id is scraped from.
pub const WEB_BASE: &str = "https://soundcloud.com/";
/// Rotates periodically; used until a scraped one replaces it.
pub const FALLBACK_CLIENT_ID: &str = "QhVEWrrJKvW4uSU5u5EoI0FTXYUGzy5k";
pub const APP_VERSION: &str = "1792400581";
/// Same User-Agent as the Mac app (the follow signature hashes a token from it).
pub const USER_AGENT: &str = "SwiftCloud/0.2";

const MAX_ATTEMPTS: u32 = 3;
const MAX_RATE_HITS: i32 = 5;

/// Called once when an authenticated request gets a 401; true when the session was
/// restored (the token was replaced through `set_token`), so the request is retried.
pub type UnauthorizedHandler = Arc<dyn Fn() -> bool + Send + Sync>;

/// HTTP method of an api-v2 request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        }
    }
}

/// One page of a list endpoint: `{collection, next_href, total_results}`, or a bare
/// array (some endpoints), which is a single last page.
#[derive(Clone, Debug, Default)]
pub struct RawPage {
    pub collection: Vec<Value>,
    pub next_href: Option<String>,
    pub total: Option<i64>,
}

impl RawPage {
    pub fn from_json(j: Value) -> Self {
        match j {
            Value::Array(collection) => Self { collection, next_href: None, total: None },
            mut j => Self {
                collection: match j["collection"].take() {
                    Value::Array(a) => a,
                    _ => Vec::new(),
                },
                next_href: j["next_href"].as_str().filter(|s| !s.is_empty()).map(str::to_string),
                total: j["total_results"].as_i64(),
            },
        }
    }
}

/// Thread-safe api-v2 client. Cheap to share behind an `Arc`.
pub struct ApiClient {
    agent: ureq::Agent,
    base: String,
    graphql_url: String,
    web_base: String,
    token: RwLock<Option<String>>,
    /// Shared with the probe copies: an id one of them scrapes is everyone's, and the
    /// scrape (which can open a browser window) happens once for the whole family.
    client_id: Arc<RwLock<String>>,
    /// The client_id was replaced by a scraped one (scrape at most once per family).
    scraped: Arc<RwLock<bool>>,
    unauthorized: RwLock<Option<UnauthorizedHandler>>,
    /// Reads the id when the page scrape can't — bot protection serving its challenge to
    /// the app's own requests. The desktop installs one that opens the page in a browser
    /// window, lets the person pass the check and reads the id from the loaded page.
    scraper: RwLock<Option<ClientIdScraper>>,
    /// Multiplier on every retry wait (tests run with 0).
    delay_scale: f64,
    /// The official api takes a `client_id` as its own anonymous credential and then
    /// ignores the Bearer header: the connected token's reads (the account's own things,
    /// when only the official connection is live) go out without one. Set with
    /// [`Self::without_client_id`]; the official host itself is spared one regardless
    /// (see `url`).
    no_client_id: bool,
}

/// The web page's reader of last resort; see the `scraper` field.
pub type ClientIdScraper = Arc<dyn Fn() -> Option<String> + Send + Sync>;

impl std::fmt::Debug for ApiClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the token.
        f.debug_struct("ApiClient").field("base", &self.base).field("signed_in", &self.is_signed_in()).finish()
    }
}

impl ApiClient {
    /// `token`: the soundcloud.com session token (`Authorization: Bearer …`), or None
    /// for anonymous reads.
    pub fn new(token: Option<String>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .user_agent(USER_AGENT)
            .build();
        Self {
            agent,
            base: API_V2.to_string(),
            graphql_url: GRAPHQL.to_string(),
            web_base: WEB_BASE.to_string(),
            token: RwLock::new(token.filter(|t| !t.is_empty())),
            client_id: Arc::new(RwLock::new(FALLBACK_CLIENT_ID.to_string())),
            scraped: Arc::new(RwLock::new(false)),
            unauthorized: RwLock::new(None),
            scraper: RwLock::new(None),
            delay_scale: 1.0,
            no_client_id: false,
        }
    }

    /// Install the page's reader of last resort (see the `scraper` field). Shared with
    /// the probe copies.
    pub fn set_client_id_scraper(&self, scraper: Option<ClientIdScraper>) {
        *self.scraper.write().unwrap() = scraper;
    }

    /// The requests carry no `client_id` (the official api's Bearer reads; see the
    /// struct field).
    pub fn without_client_id(mut self) -> Self {
        self.no_client_id = true;
        self
    }

    /// Pin the client_id (skips scraping).
    pub fn with_client_id(self, id: &str) -> Self {
        *self.client_id.write().unwrap() = id.to_string();
        *self.scraped.write().unwrap() = true;
        self
    }

    /// Point api-v2 requests at another host (a mock server in tests). Must end in `/`.
    pub fn with_base_url(mut self, base: &str) -> Self {
        self.base = with_slash(base);
        self
    }

    /// Point GraphQL operations at another host (a mock server in tests).
    pub fn with_graphql_url(mut self, url: &str) -> Self {
        self.graphql_url = url.to_string();
        self
    }

    /// Where the client_id scrape reads soundcloud.com's HTML from.
    pub fn with_web_base(mut self, base: &str) -> Self {
        self.web_base = with_slash(base);
        self
    }

    /// Scale retry and rate-limit waits (0 = no waiting; tests).
    pub fn with_retry_delay_scale(mut self, scale: f64) -> Self {
        self.delay_scale = scale.max(0.0);
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub fn client_id(&self) -> String {
        self.client_id.read().unwrap().clone()
    }

    pub fn is_signed_in(&self) -> bool {
        self.token.read().unwrap().is_some()
    }

    /// Replace the session token (sign-in, account switch, refresh). Empty = signed out.
    pub fn set_token(&self, token: Option<String>) {
        *self.token.write().unwrap() = token.filter(|t| !t.is_empty());
    }
    /// A copy for one-off reads that must not disturb this client's session: the token
    /// to try set directly, no 401 handler (its refresh would re-auth whatever account
    /// the handler remembers, behind the caller's back). Shares the agent and client_id.
    pub fn probe_client(&self, token: &str) -> Self {
        Self {
            agent: self.agent.clone(),
            base: self.base.clone(),
            graphql_url: self.graphql_url.clone(),
            web_base: self.web_base.clone(),
            token: RwLock::new(Some(token.to_string())),
            client_id: self.client_id.clone(),
            scraped: self.scraped.clone(),
            unauthorized: RwLock::new(None),
            scraper: RwLock::new(self.scraper.read().unwrap().clone()),
            delay_scale: self.delay_scale,
            no_client_id: self.no_client_id,
        }
    }

    /// The site (ends with a slash); none for a client pointed at a mock, which has no
    /// business with the real one.
    pub fn web_base(&self) -> Option<&str> {
        let elsewhere = self.base != API_V2 && self.web_base == WEB_BASE;
        (!elsewhere).then_some(self.web_base.as_str())
    }

    /// See [`UnauthorizedHandler`].
    pub fn set_unauthorized_handler(&self, handler: Option<UnauthorizedHandler>) {
        *self.unauthorized.write().unwrap() = handler;
    }

    /// Shared HTTP agent (also used for media fetches, which carry no auth).
    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// api-v2 URL with the standard params injected, sorted like SCClient.url.
    pub fn url(&self, path: &str, query: &[(&str, &str)]) -> String {
        let base = url::Url::parse(&self.base).expect("base url");
        let path = path.trim_start_matches('/');
        let (path, existing) = path.split_once('?').unwrap_or((path, ""));
        let mut url = base.join(path).unwrap_or(base);
        let mut all: Vec<(String, String)> = url::form_urlencoded::parse(existing.as_bytes()).into_owned().collect();
        let mut set = |k: &str, v: &str| {
            all.retain(|(n, _)| n != k);
            all.push((k.to_string(), v.to_string()));
        };
        // The official api takes a `client_id` as its own anonymous credential and then
        // ignores the Bearer header (401 "must contain the Authorization header"), so the
        // connected token's reads go out without one.
        if !self.no_client_id && self.base != OFFICIAL_API {
            set("client_id", &self.client_id());
        }
        set("app_version", APP_VERSION);
        set("app_locale", "en");
        set("linked_partitioning", "1");
        for (k, v) in query.iter().filter(|(_, v)| !v.is_empty()) {
            set(k, v);
        }
        all.sort_by(|a, b| a.0.cmp(&b.0));
        url.query_pairs_mut().clear().extend_pairs(all);
        url.into()
    }

    /// GET an api-v2 path; JSON body.
    pub fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.perform_json(Method::Get, None, || self.url(path, query))
    }

    /// GET an absolute URL with the standard headers; client_id appended if missing
    /// (transcoding resolve links, `next_href`).
    pub fn get_absolute(&self, url: &str) -> Result<Value> {
        self.perform_json(Method::Get, None, || self.with_current_client_id(url))
    }

    /// Any method on an api-v2 path, with an optional JSON body. Empty responses are
    /// `Value::Null`.
    pub fn request(&self, method: Method, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value> {
        let body = body.map(|b| serde_json::to_vec(b).expect("json"));
        self.perform_json(method, body.as_deref(), || self.url(path, query))
    }

    pub fn put(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        self.request(Method::Put, path, &[], body)
    }

    pub fn post(&self, path: &str, body: Option<&Value>) -> Result<Value> {
        self.request(Method::Post, path, &[], body)
    }

    /// [`Self::post`] sent as the browser's site session: the given `Authorization`
    /// header value (the site's `OAuth <JWT>`), the browser's User-Agent and the site as
    /// origin — the shape soundcloud.com's own writes take (a play into the account's
    /// history is only recorded then).
    pub fn post_as(&self, path: &str, body: &Value, authorization: &str, user_agent: &str) -> Result<Value> {
        let body = serde_json::to_vec(body).expect("json");
        let url = self.url(path, &[]);
        let mut attempt = 0;
        loop {
            let req = self
                .agent
                .post(&url)
                .set("Accept", "application/json")
                .set("Content-Type", "application/json")
                .set("Authorization", authorization)
                .set("User-Agent", user_agent)
                .set("Origin", "https://soundcloud.com")
                .set("Referer", "https://soundcloud.com/");
            match read_json(req.send_bytes(&body)) {
                Err(Error::Transport(_) | Error::Http { status: 500.., .. }) if attempt < MAX_ATTEMPTS - 1 => {
                    attempt += 1;
                    self.pause(0.4 * 2f64.powi(attempt as i32 - 1));
                }
                other => return other,
            }
        }
    }

    pub fn delete(&self, path: &str) -> Result<()> {
        self.request(Method::Delete, path, &[], None).map(|_| ())
    }

    /// POST a GraphQL operation (SCClient.graphQL): the response's `data`, or a decoding
    /// error when it carries `errors`.
    pub fn graphql(&self, operation: &str, query: &str, variables: Value) -> Result<Value> {
        self.graphql_with(operation, query, variables, &[], false)
    }

    /// [`Self::graphql`] as the browser `pass` belongs to: SoundCloud's gatekeeper
    /// (DataDome) refuses an app's GraphQL mutations, and lets through a request that
    /// carries a browser's `datadome` cookie with that browser's own User-Agent (and the
    /// site as its origin) — the same request the page would make.
    pub fn graphql_as(
        &self,
        operation: &str,
        query: &str,
        variables: Value,
        pass: &crate::browser::GatePass,
    ) -> Result<Value> {
        let cookie = format!("datadome={}", pass.cookie);
        let headers = [
            ("User-Agent", pass.user_agent.as_str()),
            ("Cookie", cookie.as_str()),
            ("Origin", "https://soundcloud.com"),
            ("Referer", "https://soundcloud.com/"),
        ];
        self.graphql_with(operation, query, variables, &headers, false)
    }

    fn graphql_with(
        &self,
        operation: &str,
        query: &str,
        variables: Value,
        extra: &[(&str, &str)],
        partial: bool,
    ) -> Result<Value> {
        let body = serde_json::to_vec(&serde_json::json!({
            "operationName": operation, "query": query, "variables": variables,
        }))
        .expect("json");
        let mut headers = vec![("Apollographql-Client-Name", "v2")];
        headers.extend_from_slice(extra);
        let mut j = self.perform_json_with(Method::Post, Some(&body), &headers, || self.graphql_url.clone())?;
        let has_data = !j["data"].is_null() && j["data"].as_object().is_none_or(|d| d.values().any(|v| !v.is_null()));
        if let Some(first) = j["errors"].as_array().and_then(|e| e.first()).filter(|_| !(partial && has_data)) {
            let message = first["message"].as_str().unwrap_or("error");
            return Err(Error::Decoding(format!("GraphQL {operation}: {message}")));
        }
        Ok(j["data"].take())
    }

    /// One page of a list endpoint (first page by path, later ones by `next_href`).
    pub fn page(&self, path: &str, query: &[(&str, &str)], next: Option<&str>) -> Result<RawPage> {
        let j = match next {
            Some(next) => self.get_absolute(next)?,
            None => self.get(path, query)?,
        };
        Ok(RawPage::from_json(j))
    }

    /// Follows `next_href` chains (SCClient.pages), handing each page's collection to
    /// `on_page`. `max_pages` caps the walk; None goes to the end. Stops early when the
    /// server hands back the URL it just answered (a cursor that doesn't move would
    /// otherwise loop forever).
    pub fn pages(
        &self,
        path: &str,
        query: &[(&str, &str)],
        max_pages: Option<usize>,
        mut on_page: impl FnMut(Vec<Value>) -> Result<()>,
    ) -> Result<()> {
        let mut next = Some(self.url(path, query));
        let mut count = 0;
        while let Some(u) = next.take() {
            let page = RawPage::from_json(self.get_absolute(&u)?);
            on_page(page.collection)?;
            count += 1;
            if max_pages.is_some_and(|m| count >= m) {
                break;
            }
            next = page.next_href.filter(|n| *n != u);
        }
        Ok(())
    }

    /// Every item of an ids endpoint (`…/ids?limit=200`, Libraries.fetchAllIDs): stops
    /// at the first empty page as Swift does.
    pub fn all_ids(&self, path: &str, page_size: usize) -> Result<Vec<i64>> {
        self.all_items(path, &[("limit", &page_size.to_string())], int_coerced)
    }

    /// Every decoded item of a paged endpoint, stopping at the first empty page.
    pub fn all_items<T>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        mut decode: impl FnMut(&Value) -> Option<T>,
    ) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut next = Some(self.url(path, query));
        while let Some(u) = next.take() {
            let page = RawPage::from_json(self.get_absolute(&u)?);
            if page.collection.is_empty() {
                break;
            }
            out.extend(page.collection.iter().filter_map(&mut decode));
            next = page.next_href.filter(|n| *n != u);
        }
        Ok(out)
    }

    /// Form-urlencoded POST to an absolute URL (oauth/token exchange). No client_id
    /// injection, no session token.
    pub fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Value> {
        let mut pairs: Vec<String> = form
            .iter()
            .map(|(k, v)| url::form_urlencoded::Serializer::new(String::new()).append_pair(k, v).finish())
            .collect();
        pairs.sort();
        let body = pairs.join("&").into_bytes();
        let mut attempt = 0;
        loop {
            let req = self.agent.post(url).set("Accept", "application/json").set("Content-Type", FORM);
            match read_json(req.send_bytes(&body)) {
                Err(Error::Transport(_) | Error::Http { status: 500.., .. }) if attempt < MAX_ATTEMPTS - 1 => {
                    attempt += 1;
                    self.pause(0.4 * 2f64.powi(attempt as i32 - 1));
                }
                other => return other,
            }
        }
    }

    /// `GET /tracks/<id>` (Catalog.track without the cache).
    pub fn track(&self, id: i64) -> Result<Track> {
        let j = self.get(&format!("tracks/{id}"), &[])?;
        Track::from_json(&j).ok_or_else(|| Error::Decoding(format!("track {id}")))
    }

    /// The URL with `client_id` replaced by the current one (a `next_href` carries
    /// whatever id the previous page was signed with).
    fn with_current_client_id(&self, url: &str) -> String {
        let Ok(mut u) = url::Url::parse(url) else {
            return url.to_string();
        };
        // The official api takes a client_id as its own credential and ignores the Bearer
        // header then (see `url`); its next pages go out without one. Elsewhere the stale
        // id is swapped for the current one.
        let keep_client_id = !self.no_client_id && self.base != OFFICIAL_API;
        let pairs: Vec<(String, String)> = u.query_pairs().into_owned().filter(|(k, _)| k != "client_id").collect();
        u.query_pairs_mut().clear().extend_pairs(pairs);
        if keep_client_id {
            u.query_pairs_mut().append_pair("client_id", &self.client_id());
        }
        u.into()
    }

    /// Sends with the retry policy in the module docs.
    fn perform_json(&self, method: Method, body: Option<&[u8]>, make_url: impl Fn() -> String) -> Result<Value> {
        self.perform_json_with(method, body, &[], make_url)
    }

    fn perform_json_with(
        &self,
        method: Method,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
        make_url: impl Fn() -> String,
    ) -> Result<Value> {
        let mut attempt = 0;
        let mut rate_hits = 0;
        let mut rescraped = false;
        let mut reauthed = false;
        loop {
            let token = self.token.read().unwrap().clone();
            match self.send(method, &make_url(), body, headers, token.as_deref()) {
                Ok(v) => return Ok(v),
                Err(Error::Http { status: 401 | 403, .. }) if !rescraped && self.refresh_client_id() => {
                    rescraped = true;
                }
                Err(Error::Http { status: 401, body }) if token.is_some() && !reauthed => {
                    reauthed = true;
                    // Another request already renewed the session while this one was in
                    // flight: send it again with the new token instead of refreshing twice
                    // (a refresh token is spent by its first use).
                    if self.token.read().unwrap().as_ref().is_some_and(|now| Some(now) != token.as_ref()) {
                        continue;
                    }
                    let handler = self.unauthorized.read().unwrap().clone();
                    if !handler.is_some_and(|h| h()) {
                        return Err(Error::Http { status: 401, body });
                    }
                }
                Err(Error::RateLimited { retry_after }) => {
                    rate_hits += 1;
                    if rate_hits >= MAX_RATE_HITS {
                        return Err(Error::RateLimited { retry_after });
                    }
                    self.pause(retry_after.unwrap_or(2.0 * 2f64.powi(rate_hits - 1)).min(45.0));
                }
                Err(e @ (Error::Transport(_) | Error::Http { status: 500.., .. })) => {
                    if attempt >= MAX_ATTEMPTS - 1 {
                        return Err(e);
                    }
                    attempt += 1;
                    self.pause(0.4 * 2f64.powi(attempt as i32 - 1));
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn pause(&self, seconds: f64) {
        let s = seconds * self.delay_scale;
        if s > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(s));
        }
    }

    fn send(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
        token: Option<&str>,
    ) -> Result<Value> {
        let mut req = self.agent.request(method.as_str(), url).set("Accept", "application/json");
        for (name, value) in headers {
            req = req.set(name, value);
        }
        if let Some(token) = token {
            // Bearer: api-v2 refuses the `OAuth` scheme the site used to accept (the
            // session tokens it issues now answer 401 under it, 200 under Bearer).
            req = req.set("Authorization", &format!("Bearer {token}"));
        }
        let resp = match body {
            Some(b) => req.set("Content-Type", "application/json").send_bytes(b),
            None => req.call(),
        };
        read_json(resp)
    }

    /// Scrape a current client_id once; true when it changed. The page's own scrape
    /// comes first; when bot protection hands the app's request a challenge instead of
    /// the page, the installed browser reader (see the `scraper` field) is asked —
    /// a person passes the check in a window the desktop opens. An id is only adopted
    /// when SoundCloud's api accepts it (the old one stays otherwise).
    fn refresh_client_id(&self) -> bool {
        // A client that sends no client_id (the official api's reads) can't be helped by
        // a new one, and must not spend the family's one scrape.
        if self.no_client_id || self.base == OFFICIAL_API {
            return false;
        }
        {
            let mut scraped = self.scraped.write().unwrap();
            if *scraped {
                return false;
            }
            *scraped = true;
        }
        let http_id = scrape_client_id_from(&self.agent, &self.web_base);
        let candidates: Vec<String> = match http_id {
            Some(id) => vec![id],
            None => {
                let browser = self.scraper.read().unwrap().clone();
                let Some(browser) = browser else { return false };
                crate::diag!("api: the page scrape came back empty; the browser window reads the id");
                browser().into_iter().collect()
            }
        };
        for id in candidates {
            if id == self.client_id() || !self.client_id_works(&id) {
                continue;
            }
            *self.client_id.write().unwrap() = id;
            return true;
        }
        false
    }

    /// The api accepts the id for a public read (guards against bot protection's
    /// lookalike; see `refresh_client_id`).
    fn client_id_works(&self, id: &str) -> bool {
        self.agent
            .get(&format!("{}tracks?ids=1&client_id={id}", self.base))
            .timeout(Duration::from_secs(15))
            .call()
            .is_ok_and(|r| r.status() == 200)
    }
}

const FORM: &str = "application/x-www-form-urlencoded";

fn with_slash(s: &str) -> String {
    if s.ends_with('/') {
        s.to_string()
    } else {
        format!("{s}/")
    }
}

/// JSON body of a response, or the error it stands for. Shared with the official API
/// client (`auth`), which talks to other hosts with the same conventions.
pub(crate) fn read_json(resp: std::result::Result<ureq::Response, ureq::Error>) -> Result<Value> {
    match resp {
        Ok(resp) => {
            let mut body = Vec::new();
            resp.into_reader().take(64 << 20).read_to_end(&mut body).map_err(|e| Error::Transport(e.to_string()))?;
            if body.iter().all(u8::is_ascii_whitespace) {
                return Ok(Value::Null);
            }
            serde_json::from_slice(&body).map_err(|e| Error::Decoding(e.to_string()))
        }
        Err(ureq::Error::Status(status, resp)) => {
            let datadome = resp.header("x-datadome").is_some();
            let retry_after = resp.header("Retry-After").and_then(|s| s.parse().ok());
            let body: String = resp.into_string().unwrap_or_default().chars().take(2000).collect();
            if status == 403 && (datadome || body.contains("captcha-delivery")) {
                return Err(Error::BlockedByBotProtection);
            }
            if status == 429 {
                return Err(Error::RateLimited { retry_after });
            }
            Err(Error::Http { status, body })
        }
        Err(ureq::Error::Transport(t)) => Err(Error::Transport(t.kind().to_string())),
    }
}

pub(crate) use crate::model_util::int_coerced;

/// Fetches soundcloud.com HTML, pulls bundle JS from a-v2.sndcdn.com and greps the
/// client_id (`client_id:"<32 alnum>"`), like SCClient.scrapeClientID.
pub fn scrape_client_id(agent: &ureq::Agent) -> Option<String> {
    scrape_client_id_from(agent, WEB_BASE)
}

/// [`scrape_client_id`] against another web host (tests).
pub fn scrape_client_id_from(agent: &ureq::Agent, web_base: &str) -> Option<String> {
    let fetch = |url: &str| -> Option<String> {
        let resp = agent.get(url).timeout(Duration::from_secs(60)).call().ok()?;
        let mut body = Vec::new();
        resp.into_reader().take(16 << 20).read_to_end(&mut body).ok()?;
        Some(String::from_utf8_lossy(&body).into_owned())
    };
    let html = fetch(web_base)?;
    if let Some(id) = client_id_near(&html) {
        return Some(id);
    }
    let mut bundles = Vec::new();
    let marker = "https://a-v2.sndcdn.com/assets/";
    let mut rest = html.as_str();
    while let Some(i) = rest.find(marker) {
        let tail = &rest[i..];
        let end = tail.find(['"', '\'']).unwrap_or(tail.len());
        if tail[..end].ends_with(".js") {
            bundles.push(tail[..end].to_string());
        }
        rest = &tail[marker.len()..];
        if bundles.len() >= 25 {
            break;
        }
    }
    bundles.iter().find_map(|b| fetch(b).and_then(|js| client_id_near(&js)))
}

/// First 32-char alnum run within 160 chars after any "client_id" occurrence.
fn client_id_near(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(i) = rest.find("client_id") {
        let after = &rest[i + "client_id".len()..];
        let mut run = String::new();
        for ch in after.chars().take(160) {
            if ch.is_alphanumeric() || ch == '_' {
                run.push(ch);
                if run.chars().count() == 32 {
                    return Some(run);
                }
            } else {
                run.clear();
            }
        }
        rest = after;
    }
    None
}

#[cfg(test)]
#[path = "api_tests.rs"]
mod net_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_injects_and_sorts_params() {
        let c = ApiClient::new(None).with_client_id("abc");
        let u = c.url("/tracks", &[("ids", "1,2"), ("empty", "")]);
        assert_eq!(
            u,
            "https://api-v2.soundcloud.com/tracks?app_locale=en&app_version=1792400581&client_id=abc&ids=1%2C2&linked_partitioning=1"
        );
        let u = c.url("featured_tracks/top/All%20genres?limit=5", &[]);
        assert!(u.starts_with("https://api-v2.soundcloud.com/featured_tracks/top/All%20genres?"));
        assert!(u.contains("limit=5"));
    }

    #[test]
    fn url_respects_a_configured_base() {
        let c = ApiClient::new(None).with_client_id("abc").with_base_url("http://127.0.0.1:9/mock");
        assert!(c.url("me/track_likes/ids", &[]).starts_with("http://127.0.0.1:9/mock/me/track_likes/ids?"));
    }

    #[test]
    fn scrapes_client_id_from_text() {
        let js = r#"x={client_id:"AbCdEfGhIjKlMnOpQrStUvWxYz012345",y:1}"#;
        assert_eq!(client_id_near(js).as_deref(), Some("AbCdEfGhIjKlMnOpQrStUvWxYz012345"));
        assert_eq!(client_id_near("client_id: short"), None);
    }

    #[test]
    fn pages_decode_both_shapes() {
        let p = RawPage::from_json(serde_json::json!({"collection": [1, 2], "next_href": "x", "total_results": 9}));
        assert_eq!((p.collection.len(), p.next_href.as_deref(), p.total), (2, Some("x"), Some(9)));
        let p = RawPage::from_json(serde_json::json!([1, 2, 3]));
        assert_eq!((p.collection.len(), p.next_href), (3, None));
        let p = RawPage::from_json(serde_json::json!({"collection": [], "next_href": null}));
        assert!(p.collection.is_empty() && p.next_href.is_none());
    }
}
