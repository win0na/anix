//! Remote image fetching worker (Pass 2).
//!
//! One dedicated `rex-anix-fetch` thread serves all blocks. The event loop only
//! enqueues requests and takes outcomes on `wake`; the worker never touches
//! `Cx` or stdout. Every accepted request receives exactly one outcome unless
//! its block is unregistered (or re-registered with a new epoch).

use std::any::Any;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rex_block::Cx;
use ureq::Agent;
use ureq::Error as UreqError;
use ureq::config::Config as UreqConfig;
use ureq::http::header::{
    ACCEPT, ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, USER_AGENT,
};
use ureq::http::{HeaderMap, Uri};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use url::{Host, Url};

use super::POLL;

pub const MAX_REMOTE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 3;
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
pub const FETCH_CACHE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_FETCH_PENDING_PER_BLOCK: usize = 8;

const QUEUE_CAP: usize = 16;
const MAX_RESULTS_PER_BLOCK: usize = 64;
const MAX_URL_LEN: usize = 2048;
const CACHE_DEFAULT_TTL: Duration = Duration::from_secs(300);
const CACHE_MAX_TTL_SECS: u64 = 3600;
const HOP_TIMEOUT_CAP: Duration = Duration::from_secs(5);
const USER_AGENT_VALUE: &str = "rex-anix-images/1";

#[derive(Clone, Debug)]
pub struct Fetched {
    pub bytes: Arc<Vec<u8>>,
    pub final_url: String,
    pub version: u64,
    pub content_type: Option<String>,
}

#[derive(Debug)]
pub struct FetchOutcome {
    pub epoch: u64,
    pub seq: u64,
    pub request_id: u64,
    pub url: String,
    pub result: Result<Arc<Fetched>, String>,
}

struct FetchJob {
    block_id: String,
    epoch: u64,
    seq: u64,
    request_id: u64,
    url: String,
}

struct FetchState {
    next_epoch: u64,
    live: HashMap<String, u64>,
    latest: HashMap<(String, u64), u64>,
    results: HashMap<String, Vec<FetchOutcome>>,
    outstanding: HashMap<(String, u64), usize>,
    queue: VecDeque<FetchJob>,
    worker_started: bool,
    processing: bool,
}

impl FetchState {
    fn new() -> Self {
        Self {
            next_epoch: 0,
            live: HashMap::new(),
            latest: HashMap::new(),
            results: HashMap::new(),
            outstanding: HashMap::new(),
            queue: VecDeque::new(),
            worker_started: false,
            processing: false,
        }
    }
}

static FETCH_WORKER: LazyLock<(Mutex<FetchState>, Condvar)> =
    LazyLock::new(|| (Mutex::new(FetchState::new()), Condvar::new()));

fn state() -> MutexGuard<'static, FetchState> {
    FETCH_WORKER.0.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn register(block_id: &str) -> u64 {
    let mut state = state();
    state.next_epoch = state.next_epoch.wrapping_add(1);
    if state.next_epoch == 0 {
        state.next_epoch = 1;
    }
    let epoch = state.next_epoch;
    state.live.insert(block_id.to_owned(), epoch);
    state.results.remove(block_id);
    state.outstanding.retain(|(block, _), _| block != block_id);
    state.latest.retain(|(block, _), _| block != block_id);
    epoch
}

pub fn unregister(block_id: &str) {
    let mut state = state();
    state.live.remove(block_id);
    state.results.remove(block_id);
    state.outstanding.retain(|(block, _), _| block != block_id);
    state.latest.retain(|(block, _), _| block != block_id);
}

pub fn take_results(block_id: &str, epoch: u64) -> Vec<FetchOutcome> {
    let mut state = state();
    let all = state.results.remove(block_id).unwrap_or_default();
    all.into_iter()
        .filter(|outcome| outcome.epoch == epoch)
        .collect()
}

fn enqueue(job: FetchJob) -> bool {
    let (lock, ready) = &*FETCH_WORKER;
    let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if state.live.get(&job.block_id) != Some(&job.epoch) {
        return false;
    }
    if state.queue.len() >= QUEUE_CAP {
        return false;
    }
    let stored = state.results.get(&job.block_id).map_or(0, Vec::len);
    let outstanding_key = (job.block_id.clone(), job.epoch);
    let outstanding = state
        .outstanding
        .get(&outstanding_key)
        .copied()
        .unwrap_or(0);
    if stored + outstanding >= MAX_RESULTS_PER_BLOCK {
        return false;
    }
    if !state.worker_started {
        match thread::Builder::new()
            .name("rex-anix-fetch".into())
            .spawn(fetch_worker_main)
        {
            Ok(_) => state.worker_started = true,
            Err(e) => {
                crate::log::line(&format!("cannot start the fetch worker thread: {e}"));
                return false;
            }
        }
    }
    *state.outstanding.entry(outstanding_key).or_insert(0) += 1;
    state
        .latest
        .insert((job.block_id.clone(), job.epoch), job.seq);
    state.queue.push_back(job);
    ready.notify_one();
    true
}

/// Per-block fetch job bookkeeping. Mirrors `imaging::Jobs`, but requests go to
/// the dedicated fetch worker.
#[derive(Debug)]
pub struct FetchJobs {
    epoch: u64,
    pending: usize,
    next_seq: u64,
}

impl FetchJobs {
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            pending: 0,
            next_seq: 0,
        }
    }

    #[allow(dead_code)] // wired by the viewer lane
    pub fn fetch(&mut self, cx: &mut Cx<'_>, request_id: u64, url: &str) -> Option<u64> {
        let seq = self.submit(cx.id(), request_id, url)?;
        cx.wake_in(POLL);
        Some(seq)
    }

    fn submit(&mut self, block_id: &str, request_id: u64, url: &str) -> Option<u64> {
        if self.pending >= MAX_FETCH_PENDING_PER_BLOCK {
            return None;
        }
        let next_seq = self.next_seq.wrapping_add(1);
        let seq = if next_seq == 0 { 1 } else { next_seq };
        let job = FetchJob {
            block_id: block_id.to_owned(),
            epoch: self.epoch,
            seq,
            request_id,
            url: url.to_owned(),
        };
        if !enqueue(job) {
            return None;
        }
        self.next_seq = seq;
        self.pending = self.pending.saturating_add(1);
        Some(seq)
    }

    pub fn finish(&mut self) {
        self.pending = self.pending.saturating_sub(1);
    }

    pub fn pending(&self) -> usize {
        self.pending
    }

    #[allow(dead_code)] // wired by the viewer lane
    pub fn reschedule(&self, cx: &mut Cx<'_>) {
        if self.pending > 0 {
            cx.wake_in(POLL);
        }
    }
}

fn fetch_worker_main() {
    let mut fetcher = Fetcher::new(worker_policy());
    let (lock, ready) = &*FETCH_WORKER;
    loop {
        let job = {
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(job) = state.queue.pop_front() {
                    state.processing = true;
                    break job;
                }
                state = ready.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };

        let live = {
            let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            state.live.get(&job.block_id) == Some(&job.epoch)
                && state
                    .latest
                    .contains_key(&(job.block_id.clone(), job.epoch))
        };

        let result = if !live {
            None
        } else {
            let result = match catch_unwind(AssertUnwindSafe(|| {
                #[cfg(test)]
                test_hook::run(&job.block_id, job.epoch, job.seq);
                fetcher.fetch(&job.url)
            })) {
                Ok(result) => result,
                Err(panic) => Err(format!(
                    "the fetch job panicked: {}",
                    panic_message(&*panic)
                )),
            };
            Some(result)
        };

        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.processing = false;
        let outstanding_key = (job.block_id.clone(), job.epoch);
        if let Some(count) = state.outstanding.get_mut(&outstanding_key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.outstanding.remove(&outstanding_key);
            }
        }
        let Some(result) = result else {
            continue;
        };
        if state.live.get(&job.block_id) != Some(&job.epoch)
            || !state
                .latest
                .contains_key(&(job.block_id.clone(), job.epoch))
        {
            continue;
        }
        let outcome = FetchOutcome {
            epoch: job.epoch,
            seq: job.seq,
            request_id: job.request_id,
            url: outcome_url(&job.url),
            result,
        };
        state
            .results
            .entry(job.block_id.clone())
            .or_default()
            .push(outcome);
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

/// Fetch policy. Production uses the public constants; tests override fields
/// (loopback, timeouts, body/cache caps) to stay fast.
#[derive(Clone, Debug)]
struct FetchPolicy {
    allow_loopback: bool,
    timeout: Duration,
    max_bytes: usize,
    max_redirects: usize,
    cache_bytes: usize,
    cache_ttl: Duration,
}

impl FetchPolicy {
    fn production() -> Self {
        Self {
            allow_loopback: false,
            timeout: FETCH_TIMEOUT,
            max_bytes: MAX_REMOTE_BYTES,
            max_redirects: MAX_REDIRECTS,
            cache_bytes: FETCH_CACHE_BYTES,
            cache_ttl: CACHE_DEFAULT_TTL,
        }
    }
}

fn worker_policy() -> FetchPolicy {
    let mut policy = FetchPolicy::production();
    #[cfg(test)]
    {
        policy.allow_loopback = true;
    }
    policy
}

struct Cached {
    fetched: Arc<Fetched>,
    size: usize,
    expires_at: Instant,
    last_used: u64,
}

struct ByteLru {
    entries: HashMap<String, Cached>,
    total: usize,
    capacity: usize,
    clock: u64,
}

impl ByteLru {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total: 0,
            capacity,
            clock: 0,
        }
    }

    fn get(&mut self, key: &str, now: Instant) -> Option<Arc<Fetched>> {
        let expired = match self.entries.get(key) {
            Some(entry) => entry.expires_at <= now,
            None => return None,
        };
        if expired {
            if let Some(entry) = self.entries.remove(key) {
                self.total = self.total.saturating_sub(entry.size);
            }
            return None;
        }
        self.clock = self.clock.wrapping_add(1);
        let entry = self.entries.get_mut(key)?;
        entry.last_used = self.clock;
        Some(entry.fetched.clone())
    }

    fn insert(&mut self, key: String, fetched: Arc<Fetched>, expires_at: Instant) {
        let size = fetched.bytes.len();
        if size > self.capacity {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total = self.total.saturating_sub(old.size);
        }
        while self.total + size > self.capacity {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            let Some(victim) = victim else {
                break;
            };
            if let Some(old) = self.entries.remove(&victim) {
                self.total = self.total.saturating_sub(old.size);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            Cached {
                fetched,
                size,
                expires_at,
                last_used: self.clock,
            },
        );
        self.total += size;
    }
}

struct Fetcher {
    agent: Agent,
    cache: ByteLru,
    policy: FetchPolicy,
    next_version: u64,
}

impl Fetcher {
    fn new(policy: FetchPolicy) -> Self {
        let agent = build_agent(&policy);
        let cache = ByteLru::new(policy.cache_bytes);
        Self {
            agent,
            cache,
            policy,
            next_version: 0,
        }
    }

    fn next_version(&mut self) -> u64 {
        self.next_version = self.next_version.wrapping_add(1);
        if self.next_version == 0 {
            self.next_version = 1;
        }
        self.next_version
    }

    fn fetch(&mut self, input: &str) -> Result<Arc<Fetched>, String> {
        let url = normalize_new_url(input, self.policy.allow_loopback)?;
        let key = url.as_str().to_owned();
        if let Some(hit) = self.cache.get(&key, Instant::now()) {
            return Ok(hit);
        }
        let response = self.fetch_with_redirects(&url)?;
        let version = self.next_version();
        let fetched = Arc::new(Fetched {
            bytes: Arc::new(response.bytes),
            final_url: response.final_url,
            version,
            content_type: response.content_type,
        });
        if let Some(ttl) = response.cache_ttl {
            let now = Instant::now();
            let expires_at = now.checked_add(ttl).unwrap_or(now);
            self.cache.insert(key, fetched.clone(), expires_at);
        }
        Ok(fetched)
    }

    fn fetch_with_redirects(&self, initial: &Url) -> Result<FetchedResponse, String> {
        let deadline = Instant::now()
            .checked_add(self.policy.timeout)
            .ok_or_else(|| "fetch timeout is too large".to_owned())?;
        let mut current = initial.clone();
        let mut visited = HashSet::new();
        visited.insert(current.as_str().to_owned());
        let mut redirects = 0usize;

        loop {
            validate_url_object(&current, self.policy.allow_loopback)?;
            let remaining = match deadline.checked_duration_since(Instant::now()) {
                Some(remaining) if !remaining.is_zero() => remaining,
                _ => {
                    return Err(format!(
                        "request timed out for {}",
                        redact_url(&current)
                    ));
                }
            };
            let hop = remaining.min(HOP_TIMEOUT_CAP);
            let redacted = redact_url(&current);

            let request = self
                .agent
                .get(current.as_str())
                .header(ACCEPT, "image/*")
                .header(ACCEPT_ENCODING, "identity")
                .header(USER_AGENT, USER_AGENT_VALUE)
                .config()
                .timeout_global(Some(remaining))
                .timeout_resolve(Some(hop))
                .timeout_connect(Some(hop))
                .timeout_recv_response(Some(hop))
                .timeout_recv_body(Some(hop))
                .http_status_as_error(false)
                .build();
            let mut response = request
                .call()
                .map_err(|error| map_fetch_error(error, &current))?;
            let status = response.status().as_u16();

            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirects >= self.policy.max_redirects {
                    return Err(format!(
                        "too many redirects (max {}) for {redacted}",
                        self.policy.max_redirects
                    ));
                }
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        format!("redirect response missing Location for {redacted}")
                    })?;
                if raw_authority_has_at(location) {
                    return Err(format!(
                        "refused redirect from {redacted}: URL credentials are not allowed"
                    ));
                }
                let next = current.join(location).map_err(|_| {
                    format!("invalid redirect Location from {redacted}")
                })?;
                let next = normalize_parsed_url(next, self.policy.allow_loopback)
                    .map_err(|reason| {
                        format!("refused redirect from {redacted}: {reason}")
                    })?;
                if !visited.insert(next.as_str().to_owned()) {
                    return Err(format!("redirect loop for {}", redact_url(&next)));
                }
                redirects += 1;
                current = next;
                continue;
            }

            if !(200..300).contains(&status) {
                return Err(format!("HTTP {status} for {redacted}"));
            }

            let content_length = response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok());
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let cache_ttl = compute_cache_ttl(response.headers(), &self.policy);
            if let Some(length) = content_length {
                if length > self.policy.max_bytes as u64 {
                    return Err(format!(
                        "response exceeds the {} byte limit for {redacted}",
                        self.policy.max_bytes
                    ));
                }
            }
            let limit = (self.policy.max_bytes as u64).saturating_add(1);
            let bytes = response
                .body_mut()
                .with_config()
                .limit(limit)
                .read_to_vec()
                .map_err(|error| map_fetch_error(error, &current))?;
            if bytes.len() > self.policy.max_bytes {
                return Err(format!(
                    "response exceeds the {} byte limit for {redacted}",
                    self.policy.max_bytes
                ));
            }
            if bytes.is_empty() {
                return Err(format!("empty response from {redacted}"));
            }
            return Ok(FetchedResponse {
                bytes,
                final_url: current.as_str().to_owned(),
                content_type,
                cache_ttl,
            });
        }
    }
}

struct FetchedResponse {
    bytes: Vec<u8>,
    final_url: String,
    content_type: Option<String>,
    cache_ttl: Option<Duration>,
}

fn build_agent(policy: &FetchPolicy) -> Agent {
    let base = policy.timeout;
    let hop = base.min(HOP_TIMEOUT_CAP);
    let config = Agent::config_builder()
        .proxy(None)
        .https_only(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .user_agent(USER_AGENT_VALUE)
        .accept("image/*")
        .accept_encoding("identity")
        .timeout_global(Some(base))
        .timeout_resolve(Some(base))
        .timeout_connect(Some(hop))
        .timeout_recv_response(Some(hop))
        .timeout_recv_body(Some(hop))
        .build();
    let resolver = PolicyResolver {
        inner: DefaultResolver::default(),
        allow_loopback: policy.allow_loopback,
    };
    Agent::with_parts(config, DefaultConnector::default(), resolver)
}

#[derive(Debug)]
struct PolicyResolver {
    inner: DefaultResolver,
    allow_loopback: bool,
}

impl Resolver for PolicyResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &UreqConfig,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, UreqError> {
        let scheme = uri
            .scheme_str()
            .ok_or_else(|| UreqError::BadUri("missing scheme".into()))?;
        if scheme != "http" && scheme != "https" {
            return Err(UreqError::BadUri("unsupported scheme".into()));
        }
        if let Some(authority) = uri.authority() {
            if authority.as_str().contains('@') {
                return Err(UreqError::BadUri("userinfo not allowed".into()));
            }
        }
        let host = uri
            .host()
            .ok_or_else(|| UreqError::BadUri("missing host".into()))?;
        if host.is_empty() {
            return Err(UreqError::BadUri("empty host".into()));
        }
        if host.contains('%') {
            return Err(UreqError::BadUri("zone identifier not allowed".into()));
        }
        let default_port = match scheme {
            "http" => 80,
            "https" => 443,
            _ => return Err(UreqError::BadUri("unsupported scheme".into())),
        };
        let port = uri.port_u16().unwrap_or(default_port);

        if let Some(ip) = parse_ip_literal(host)? {
            if !ip_is_public(ip, self.allow_loopback) {
                return Err(blocked_error(ip));
            }
            let mut result = Resolver::empty(self);
            result.push(SocketAddr::new(ip, port));
            return Ok(result);
        }

        let resolved = self.inner.resolve(uri, config, timeout)?;
        if let Err(ip) = all_public(&resolved, self.allow_loopback) {
            return Err(blocked_error(ip));
        }
        let mut result = Resolver::empty(self);
        for addr in resolved.iter() {
            result.push(*addr);
        }
        if result.is_empty() {
            return Err(UreqError::HostNotFound);
        }
        Ok(result)
    }
}

fn parse_ip_literal(host: &str) -> Result<Option<IpAddr>, UreqError> {
    if let Some(inner) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if inner.contains('%') {
            return Err(UreqError::BadUri("zone identifier not allowed".into()));
        }
        let ip = inner
            .parse::<Ipv6Addr>()
            .map_err(|_| UreqError::BadUri("invalid IPv6 host".into()))?;
        return Ok(Some(IpAddr::V6(ip)));
    }
    if host.contains(':') || host.contains('[') || host.contains(']') {
        return Err(UreqError::BadUri("invalid host".into()));
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(Some(IpAddr::V4(ip)));
    }
    Ok(None)
}

fn all_public(addrs: &[SocketAddr], allow_loopback: bool) -> Result<(), IpAddr> {
    for addr in addrs {
        if !ip_is_public(addr.ip(), allow_loopback) {
            return Err(addr.ip());
        }
    }
    Ok(())
}

fn blocked_error(ip: IpAddr) -> UreqError {
    UreqError::Io(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        format!("blocked non-public address {ip}"),
    ))
}

fn map_fetch_error(error: UreqError, url: &Url) -> String {
    let target = redact_url(url);
    match error {
        UreqError::StatusCode(code) => format!("HTTP {code} for {target}"),
        UreqError::Timeout(reason) => {
            format!("request timed out ({reason}) for {target}")
        }
        UreqError::HostNotFound => format!("host not found for {target}"),
        UreqError::BodyExceedsLimit(_) => {
            format!("response exceeds the byte limit for {target}")
        }
        UreqError::Io(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            format!("{e} for {target}")
        }
        UreqError::Io(e)
            if e.kind() == std::io::ErrorKind::TimedOut
                || e.kind() == std::io::ErrorKind::WouldBlock =>
        {
            format!("request timed out for {target}")
        }
        UreqError::Io(e) => format!("network error ({:?}) for {target}", e.kind()),
        UreqError::ConnectionFailed => format!("connection failed for {target}"),
        UreqError::Tls(_) => format!("TLS error for {target}"),
        UreqError::TooManyRedirects => format!("too many redirects for {target}"),
        _ => format!("failed to fetch {target}"),
    }
}

fn normalize_new_url(input: &str, allow_loopback: bool) -> Result<Url, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty URL".to_owned());
    }
    if trimmed.len() > MAX_URL_LEN {
        return Err(format!("URL exceeds {MAX_URL_LEN} characters"));
    }
    let url = Url::parse(trimmed).map_err(|_| "invalid URL".to_owned())?;
    if raw_authority_has_at(trimmed) {
        return Err(format!(
            "URL credentials are not allowed for {}",
            redact_url(&url)
        ));
    }
    normalize_parsed_url(url, allow_loopback)
}

fn normalize_parsed_url(mut url: Url, allow_loopback: bool) -> Result<Url, String> {
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(format!("unsupported URL scheme '{other}'")),
    }
    if has_userinfo(&url) {
        return Err(format!(
            "URL credentials are not allowed for {}",
            redact_url(&url)
        ));
    }
    let host = url
        .host()
        .ok_or_else(|| format!("URL has no host for {}", redact_url(&url)))?;
    match &host {
        Host::Domain(name) => {
            if name.is_empty() {
                return Err("URL host is empty".to_owned());
            }
            if name.contains('%') {
                return Err(format!("invalid URL host for {}", redact_url(&url)));
            }
        }
        Host::Ipv4(ip) => {
            if !ip_is_public(IpAddr::V4(*ip), allow_loopback) {
                return Err(format!(
                    "blocked non-public address {ip} for {}",
                    redact_url(&url)
                ));
            }
        }
        Host::Ipv6(ip) => {
            if !ip_is_public(IpAddr::V6(*ip), allow_loopback) {
                return Err(format!(
                    "blocked non-public address {ip} for {}",
                    redact_url(&url)
                ));
            }
        }
    }
    if let Some(host) = url.host_str() {
        if host.contains('%') {
            return Err(format!(
                "IPv6 zone identifiers are not allowed for {}",
                redact_url(&url)
            ));
        }
    }
    url.set_fragment(None);
    if url.as_str().len() > MAX_URL_LEN {
        return Err(format!("URL exceeds {MAX_URL_LEN} characters"));
    }
    Ok(url)
}

fn raw_authority_has_at(input: &str) -> bool {
    let Some((_, rest)) = input.split_once("://") else {
        return false;
    };
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    rest[..end].contains('@')
}

fn has_userinfo(url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return true;
    }
    let rest = url
        .as_str()
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    rest[..end].contains('@')
}

fn validate_url_object(url: &Url, allow_loopback: bool) -> Result<(), String> {
    normalize_parsed_url(url.clone(), allow_loopback).map(|_| ())
}

fn redact_url(url: &Url) -> String {
    let Some(host) = url.host() else {
        return "<invalid url>".to_owned();
    };
    let mut out = String::new();
    out.push_str(url.scheme());
    out.push_str("://");
    match host {
        Host::Domain(name) => out.push_str(name),
        Host::Ipv4(ip) => out.push_str(&ip.to_string()),
        Host::Ipv6(ip) => {
            out.push('[');
            out.push_str(&ip.to_string());
            out.push(']');
        }
    }
    if let Some(port) = url.port() {
        out.push(':');
        out.push_str(&port.to_string());
    }
    out.push_str(url.path());
    out
}

fn redact_raw(input: &str) -> String {
    let without_fragment = input.split('#').next().unwrap_or("");
    let without_query = without_fragment.split('?').next().unwrap_or("");
    without_query.chars().take(MAX_URL_LEN).collect()
}

fn outcome_url(input: &str) -> String {
    let trimmed = input.trim();
    match Url::parse(trimmed) {
        Ok(mut url) => {
            url.set_fragment(None);
            if matches!(url.scheme(), "http" | "https") {
                url.as_str().to_owned()
            } else {
                redact_raw(trimmed)
            }
        }
        Err(_) => redact_raw(trimmed),
    }
}

fn compute_cache_ttl(headers: &HeaderMap, policy: &FetchPolicy) -> Option<Duration> {
    let mut cacheable = true;
    let mut max_age: Option<u64> = None;
    for value in headers.get_all(CACHE_CONTROL).iter() {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for directive in text.split(',') {
            let directive = directive.trim();
            if directive.is_empty() {
                continue;
            }
            let (name, value) = match directive.split_once('=') {
                Some((name, value)) => (name.trim(), Some(value.trim().trim_matches('"'))),
                None => (directive, None),
            };
            if name.eq_ignore_ascii_case("no-store") || name.eq_ignore_ascii_case("no-cache") {
                cacheable = false;
            } else if name.eq_ignore_ascii_case("max-age") {
                if let Some(Ok(seconds)) = value.map(|v| v.parse::<u64>()) {
                    max_age = Some(seconds);
                }
            }
        }
    }
    if !cacheable {
        return None;
    }
    match max_age {
        Some(seconds) => {
            let seconds = seconds.min(CACHE_MAX_TTL_SECS);
            if seconds == 0 {
                None
            } else {
                Some(Duration::from_secs(seconds))
            }
        }
        None => {
            let ttl = policy.cache_ttl.min(Duration::from_secs(CACHE_MAX_TTL_SECS));
            if ttl.is_zero() { None } else { Some(ttl) }
        }
    }
}

/// Explicit SSRF address classifier. `allow_loopback` is only true under the
/// internal test policy; production always passes false.
pub(crate) fn ip_is_public(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => ipv4_is_public(v4, allow_loopback),
        IpAddr::V6(v6) => ipv6_is_public(v6, allow_loopback),
    }
}

fn in_v4(ip: Ipv4Addr, base: [u8; 4], prefix: u32) -> bool {
    let bits = u32::from(ip);
    let base = u32::from(Ipv4Addr::new(base[0], base[1], base[2], base[3]));
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    (bits & mask) == (base & mask)
}

fn in_v6(ip: Ipv6Addr, base: [u16; 8], prefix: u32) -> bool {
    let bits = u128::from(ip);
    let base = u128::from(Ipv6Addr::new(
        base[0], base[1], base[2], base[3], base[4], base[5], base[6], base[7],
    ));
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    };
    (bits & mask) == (base & mask)
}

fn ipv4_is_public(ip: Ipv4Addr, allow_loopback: bool) -> bool {
    if in_v4(ip, [127, 0, 0, 0], 8) {
        return allow_loopback;
    }
    if in_v4(ip, [0, 0, 0, 0], 8)
        || in_v4(ip, [10, 0, 0, 0], 8)
        || in_v4(ip, [100, 64, 0, 0], 10)
        || in_v4(ip, [169, 254, 0, 0], 16)
        || in_v4(ip, [172, 16, 0, 0], 12)
        || in_v4(ip, [192, 0, 0, 0], 24)
        || in_v4(ip, [192, 0, 2, 0], 24)
        || in_v4(ip, [192, 88, 99, 0], 24)
        || in_v4(ip, [192, 168, 0, 0], 16)
        || in_v4(ip, [198, 18, 0, 0], 15)
        || in_v4(ip, [198, 51, 100, 0], 24)
        || in_v4(ip, [203, 0, 113, 0], 24)
        || in_v4(ip, [224, 0, 0, 0], 4)
        || in_v4(ip, [240, 0, 0, 0], 4)
        || in_v4(ip, [255, 255, 255, 255], 32)
    {
        return false;
    }
    true
}

fn ipv6_is_public(ip: Ipv6Addr, allow_loopback: bool) -> bool {
    if allow_loopback && ip == Ipv6Addr::LOCALHOST {
        return true;
    }
    if ip.is_unspecified() || ip == Ipv6Addr::LOCALHOST {
        return false;
    }
    // IPv4-translated (::ffff:0:0:0/96) is blocked entirely.
    if in_v6(ip, [0, 0, 0, 0, 0xffff, 0, 0, 0], 96) {
        return false;
    }
    let octets = ip.octets();
    // IPv4-mapped ::ffff:0:0/96 -> validate the embedded IPv4 address.
    if in_v6(ip, [0, 0, 0, 0, 0, 0xffff, 0, 0], 96) {
        let embedded = Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
        return ipv4_is_public(embedded, allow_loopback);
    }
    // IPv4-compatible ::/96 -> validate the embedded IPv4 address.
    if in_v6(ip, [0; 8], 96) {
        let embedded = Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
        return ipv4_is_public(embedded, allow_loopback);
    }
    // NAT64 64:ff9b::/96 -> validate the embedded IPv4 address.
    if in_v6(ip, [0x0064, 0xff9b, 0, 0, 0, 0, 0, 0], 96) {
        let embedded = Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
        return ipv4_is_public(embedded, allow_loopback);
    }
    // 6to4 2002::/16 -> validate the embedded IPv4 address.
    if in_v6(ip, [0x2002, 0, 0, 0, 0, 0, 0, 0], 16) {
        let embedded = Ipv4Addr::new(octets[2], octets[3], octets[4], octets[5]);
        return ipv4_is_public(embedded, allow_loopback);
    }
    if in_v6(ip, [0x0064, 0xff9b, 0x0001, 0, 0, 0, 0, 0], 48)
        || in_v6(ip, [0x0100, 0, 0, 0, 0, 0, 0, 0], 64)
        || in_v6(ip, [0x2001, 0, 0, 0, 0, 0, 0, 0], 32)
        || in_v6(ip, [0x2001, 0x0002, 0, 0, 0, 0, 0, 0], 48)
        || in_v6(ip, [0x2001, 0x0010, 0, 0, 0, 0, 0, 0], 28)
        || in_v6(ip, [0x2001, 0x0020, 0, 0, 0, 0, 0, 0], 28)
        || in_v6(ip, [0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32)
        || in_v6(ip, [0x3fff, 0, 0, 0, 0, 0, 0, 0], 20)
        || in_v6(ip, [0xfc00, 0, 0, 0, 0, 0, 0, 0], 7)
        || in_v6(ip, [0xfe80, 0, 0, 0, 0, 0, 0, 0], 10)
        || in_v6(ip, [0xfec0, 0, 0, 0, 0, 0, 0, 0], 10)
        || in_v6(ip, [0xff00, 0, 0, 0, 0, 0, 0, 0], 8)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod test_hook {
    use super::*;

    type Hook = Box<dyn FnOnce() + Send + 'static>;
    static HOOKS: LazyLock<Mutex<HashMap<(String, u64), Hook>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub(crate) fn install(block_id: &str, epoch: u64, hook: impl FnOnce() + Send + 'static) {
        HOOKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((block_id.to_owned(), epoch), Box::new(hook));
    }

    pub(crate) fn run(block_id: &str, epoch: u64, _seq: u64) {
        let hook = HOOKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(block_id.to_owned(), epoch));
        if let Some(hook) = hook {
            hook();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Mutex as StdMutex, MutexGuard as StdMutexGuard};

    use ureq::http::HeaderMap;

    fn test_policy() -> FetchPolicy {
        let mut policy = FetchPolicy::production();
        policy.allow_loopback = true;
        policy
    }

    fn block_id(tag: &str) -> String {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        format!(
            "fetch-test-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )
    }

    static WORKER_TEST_LOCK: LazyLock<StdMutex<()>> = LazyLock::new(|| StdMutex::new(()));

    fn lock_worker() -> StdMutexGuard<'static, ()> {
        WORKER_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn result_count(block_id: &str) -> usize {
        state().results.get(block_id).map_or(0, Vec::len)
    }

    fn worker_idle() -> bool {
        let state = state();
        state.queue.is_empty() && !state.processing
    }

    fn wait_until(what: &str, deadline: Duration, mut check: impl FnMut() -> bool) {
        let end = Instant::now() + deadline;
        loop {
            if check() {
                return;
            }
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn wait_results(
        block_id: &str,
        epoch: u64,
        wanted: usize,
        deadline: Duration,
    ) -> Vec<FetchOutcome> {
        let end = Instant::now() + deadline;
        let mut outcomes = Vec::new();
        loop {
            outcomes.extend(take_results(block_id, epoch));
            if outcomes.len() >= wanted || Instant::now() >= end {
                return outcomes;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn req_path(request: &str) -> String {
        let target = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("/");
        target
            .split(['?', '#'])
            .next()
            .unwrap_or("/")
            .to_owned()
    }

    fn http_response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\n");
        let mut has_length = false;
        let mut has_connection = false;
        for (name, value) in headers {
            if name.eq_ignore_ascii_case("content-length") {
                has_length = true;
            }
            if name.eq_ignore_ascii_case("connection") {
                has_connection = true;
            }
            out.push_str(name);
            out.push_str(": ");
            out.push_str(value);
            out.push_str("\r\n");
        }
        if !has_length {
            out.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        if !has_connection {
            out.push_str("Connection: close\r\n");
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    fn chunked_response(chunks: &[&[u8]]) -> Vec<u8> {
        let mut out =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for chunk in chunks {
            out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
            out.extend_from_slice(chunk);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"0\r\n\r\n");
        out
    }

    fn serve<F>(handler: F) -> (String, Arc<AtomicUsize>)
    where
        F: Fn(&str, usize, &mut std::net::TcpStream) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicUsize::new(0));
        let thread_count = count.clone();
        let handler = Arc::new(handler);
        thread::spawn(move || {
            for incoming in listener.incoming() {
                let Ok(mut stream) = incoming else {
                    break;
                };
                let index = thread_count.fetch_add(1, Ordering::SeqCst);
                let handler = handler.clone();
                thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut data = Vec::new();
                    let mut buf = [0u8; 1024];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                data.extend_from_slice(&buf[..n]);
                                if data.windows(4).any(|window| window == b"\r\n\r\n")
                                    || data.len() > 8192
                                {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let request = String::from_utf8_lossy(&data).into_owned();
                    handler(&request, index, &mut stream);
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        (format!("http://127.0.0.1:{port}/"), count)
    }

    fn write_all(stream: &mut std::net::TcpStream, bytes: &[u8]) {
        let _ = stream.write_all(bytes);
        let _ = stream.flush();
    }

    #[test]
    fn constants_match_contract() {
        assert_eq!(MAX_REMOTE_BYTES, 8 * 1024 * 1024);
        assert_eq!(MAX_REDIRECTS, 3);
        assert_eq!(FETCH_TIMEOUT, Duration::from_secs(10));
        assert_eq!(FETCH_CACHE_BYTES, 64 * 1024 * 1024);
        assert_eq!(MAX_FETCH_PENDING_PER_BLOCK, 8);
        let production = FetchPolicy::production();
        assert!(!production.allow_loopback);
        assert_eq!(production.timeout, FETCH_TIMEOUT);
        assert!(!ip_is_public(IpAddr::V4(Ipv4Addr::LOCALHOST), false));
        assert!(!ip_is_public(IpAddr::V6(Ipv6Addr::LOCALHOST), false));
    }

    #[test]
    fn ipv4_classifier_covers_all_denied_ranges_and_publics() {
        let denied = [
            "0.0.0.0",
            "0.255.255.255",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.255",
            "169.254.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.0.1",
            "192.168.255.255",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
        ];
        for text in denied {
            let ip: IpAddr = text.parse().unwrap();
            assert!(!ip_is_public(ip, false), "{text} must be blocked");
            if !text.starts_with("127.") {
                assert!(!ip_is_public(ip, true), "{text} must stay blocked");
            }
        }
        assert!(ip_is_public("127.0.0.1".parse().unwrap(), true));
        assert!(ip_is_public("127.0.0.2".parse().unwrap(), true));
        let public = [
            "1.1.1.1",
            "8.8.8.8",
            "9.9.9.9",
            "172.15.255.255",
            "172.32.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "198.17.255.255",
            "198.20.0.1",
            "223.255.255.255",
            "192.0.1.1",
            "203.0.114.1",
        ];
        for text in public {
            let ip: IpAddr = text.parse().unwrap();
            assert!(ip_is_public(ip, false), "{text} must be public");
            assert!(ip_is_public(ip, true), "{text} must be public");
        }
    }

    #[test]
    fn ipv6_classifier_covers_all_denied_ranges_and_publics() {
        let denied = [
            "::",
            "::ffff:0:7f00:1",          // IPv4-translated ::ffff:0:0:0/96
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "2001:2::1",
            "2001:10::1",
            "2001:1f::1",
            "2001:20::1",
            "2001:2f::1",
            "2001:db8::1",
            "3fff::1",
            "3fff:fff::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff00::1",
            "ff02::1",
        ];
        for text in denied {
            let ip: IpAddr = text.parse().unwrap();
            assert!(!ip_is_public(ip, false), "{text} must be blocked");
            assert!(!ip_is_public(ip, true), "{text} must stay blocked");
        }
        let loopback_v6: IpAddr = "::1".parse().unwrap();
        assert!(!ip_is_public(loopback_v6, false));
        assert!(ip_is_public(loopback_v6, true));

        let v4_embedded_denied = [
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::10.0.0.1",
            "64:ff9b::10.0.0.1",
            "64:ff9b::127.0.0.1",
            "2002:0a00:0001::1",
            "2002:7f00:0001::1",
        ];
        for text in v4_embedded_denied {
            let ip: IpAddr = text.parse().unwrap();
            assert!(!ip_is_public(ip, false), "{text} must be blocked");
        }
        // Embedded loopback is allowed only when the loopback test policy is on.
        assert!(ip_is_public("::ffff:127.0.0.1".parse().unwrap(), true));
        assert!(ip_is_public("64:ff9b::127.0.0.1".parse().unwrap(), true));

        let public = [
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "2400:cb00::1",
            "::ffff:8.8.8.8",
            "::8.8.8.8",
            "64:ff9b::8.8.8.8",
            "2002:0808:0808::1",
            "2001:30::1",
            "3fff:1000::1",
        ];
        for text in public {
            let ip: IpAddr = text.parse().unwrap();
            assert!(ip_is_public(ip, false), "{text} must be public");
        }
    }

    #[test]
    fn url_policy_rejects_bad_schemes_hosts_and_credentials() {
        assert!(normalize_new_url("", false).is_err());
        assert!(normalize_new_url("   ", false).is_err());
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/image.png",
            "data:image/png;base64,AAAA",
            "javascript:alert(1)",
            "http://",
            "http://exa mple.com/",
            "http://[fe80::1%25eth0]/",
        ] {
            assert!(
                normalize_new_url(bad, false).is_err(),
                "{bad} must be rejected"
            );
        }
        let err = normalize_new_url(
            "http://user:pass@example.com/path?token=secret#frag",
            false,
        )
        .unwrap_err();
        assert!(err.contains("credentials"), "{err}");
        assert!(!err.contains("pass"), "{err}");
        assert!(!err.contains("token"), "{err}");
        assert!(!err.contains("secret"), "{err}");
        let err = normalize_new_url("http://@example.com/path", false).unwrap_err();
        assert!(err.contains("credentials"), "{err}");

        let long = format!("http://example.com/{}", "a".repeat(MAX_URL_LEN));
        let err = normalize_new_url(&long, false).unwrap_err();
        assert!(err.contains("2048"), "{err}");

        let url = normalize_new_url("HTTP://Example.COM/a?x=1#frag", false).unwrap();
        assert_eq!(url.as_str(), "http://example.com/a?x=1");
        assert_eq!(url.host(), Some(Host::Domain("example.com".into())));
        let url = normalize_new_url("https://example.com/", false).unwrap();
        assert_eq!(url.as_str(), "https://example.com/");
    }

    #[test]
    fn url_policy_normalizes_numeric_ipv4_forms_and_blocks_private() {
        let loopback_forms = [
            "http://2130706433/",
            "http://127.1/",
            "http://0x7f.0.0.1/",
            "http://0177.0.0.1/",
            "http://0x7f000001/",
        ];
        for input in loopback_forms {
            let err = normalize_new_url(input, false).unwrap_err();
            assert!(
                err.contains("blocked non-public address 127.0.0.1"),
                "{input}: {err}"
            );
            let url = normalize_new_url(input, true).unwrap();
            assert_eq!(
                url.host(),
                Some(Host::Ipv4(Ipv4Addr::LOCALHOST)),
                "{input}"
            );
        }
        let err = normalize_new_url("http://10.1/", false).unwrap_err();
        assert!(err.contains("10.0.0.1"), "{err}");
        assert!(normalize_new_url("http://10.1/", true).is_err());
        // Metadata endpoint with a secret query must not echo the query.
        let err = normalize_new_url(
            "http://169.254.169.254/latest/meta-data?token=secret#frag",
            false,
        )
        .unwrap_err();
        assert!(err.contains("169.254.169.254"), "{err}");
        assert!(err.contains("/latest/meta-data"), "{err}");
        assert!(!err.contains("token"), "{err}");
        assert!(!err.contains("secret"), "{err}");
        // IPv6 literals.
        assert!(normalize_new_url("http://[2606:4700:4700::1111]/", false).is_ok());
        assert!(normalize_new_url("http://[fc00::1]/", false).is_err());
        assert!(normalize_new_url("http://[::ffff:10.0.0.1]/", false).is_err());
        let err = normalize_new_url("http://[::1]:8080/?token=secret", false).unwrap_err();
        assert!(err.contains("blocked non-public address ::1"), "{err}");
        assert!(!err.contains("secret"), "{err}");
        assert!(normalize_new_url("http://[::1]:8080/", true).is_ok());
    }

    #[test]
    fn resolver_is_authoritative_for_literals_and_mixed_answers() {
        let config = UreqConfig::default();
        let timeout = NextTimeout {
            after: ureq::unversioned::transport::time::Duration::from_secs(5),
            reason: ureq::Timeout::Global,
        };
        let production = PolicyResolver {
            inner: DefaultResolver::default(),
            allow_loopback: false,
        };
        let test_resolver = PolicyResolver {
            inner: DefaultResolver::default(),
            allow_loopback: true,
        };
        let uri: Uri = "http://169.254.169.254/latest?token=secret".parse().unwrap();
        let err = production.resolve(&uri, &config, timeout).unwrap_err();
        let text = err.to_string();
        assert!(text.contains("blocked non-public address"), "{text}");
        assert!(!text.contains("secret"), "{text}");

        let uri: Uri = "http://127.0.0.1:8080/x".parse().unwrap();
        assert!(production.resolve(&uri, &config, timeout).is_err());
        let addrs = test_resolver.resolve(&uri, &config, timeout).unwrap();
        assert_eq!(
            addrs.iter().copied().collect::<Vec<_>>(),
            vec!["127.0.0.1:8080".parse::<SocketAddr>().unwrap()]
        );

        let uri: Uri = "http://[::1]:8080/x".parse().unwrap();
        assert!(production.resolve(&uri, &config, timeout).is_err());
        assert!(test_resolver.resolve(&uri, &config, timeout).is_ok());

        let uri: Uri = "http://8.8.8.8:80/x".parse().unwrap();
        let addrs = production.resolve(&uri, &config, timeout).unwrap();
        assert_eq!(
            addrs.iter().copied().collect::<Vec<_>>(),
            vec!["8.8.8.8:80".parse::<SocketAddr>().unwrap()]
        );

        // Both resolver configurations must reject a mixed public/private answer.
        let mixed = [
            "8.8.8.8:80".parse::<SocketAddr>().unwrap(),
            "10.0.0.1:80".parse::<SocketAddr>().unwrap(),
        ];
        assert_eq!(
            all_public(&mixed, false),
            Err("10.0.0.1".parse::<IpAddr>().unwrap())
        );
        let loopback = ["127.0.0.1:80".parse::<SocketAddr>().unwrap()];
        assert!(all_public(&loopback, false).is_err());
        assert!(all_public(&loopback, true).is_ok());

        let uri: Uri = "ftp://example.com/x".parse().unwrap();
        assert!(production.resolve(&uri, &config, timeout).is_err());
    }

    #[test]
    fn fetch_happy_path_sets_headers_and_fields() {
        let captured = Arc::new(StdMutex::new(String::new()));
        let captured_server = captured.clone();
        let (base, count) = serve(move |request, _, stream| {
            *captured_server.lock().unwrap() = request.to_owned();
            write_all(
                stream,
                &http_response(
                    "200 OK",
                    &[("Content-Type", "image/png")],
                    b"hello-image",
                ),
            );
        });
        let mut fetcher = Fetcher::new(test_policy());
        let url = format!("{base}img.png?x=1#frag");
        let fetched = fetcher.fetch(&url).unwrap();
        assert_eq!(fetched.bytes.as_slice(), b"hello-image");
        assert_eq!(fetched.final_url, format!("{base}img.png?x=1"));
        assert_eq!(fetched.content_type.as_deref(), Some("image/png"));
        assert_eq!(fetched.version, 1);
        assert_eq!(count.load(Ordering::SeqCst), 1);

        let request = captured.lock().unwrap().to_lowercase();
        assert!(request.starts_with("get /img.png?x=1 http/1.1"), "{request}");
        assert!(request.contains("accept: image/*"), "{request}");
        assert!(request.contains("accept-encoding: identity"), "{request}");
        assert!(
            request.contains("user-agent: rex-anix-images/1"),
            "{request}"
        );
        assert!(!request.contains("cookie:"), "{request}");
        assert!(!request.contains("authorization:"), "{request}");
        assert!(!request.contains("referer:"), "{request}");
    }

    #[test]
    fn production_policy_rejects_loopback_before_any_request() {
        let (base, count) = serve(|_, _, stream| {
            write_all(stream, &http_response("200 OK", &[], b"nope"));
        });
        let mut fetcher = Fetcher::new(FetchPolicy::production());
        let err = fetcher.fetch(&base).unwrap_err();
        assert!(err.contains("blocked non-public address 127.0.0.1"), "{err}");
        assert_eq!(count.load(Ordering::SeqCst), 0);
        let port = base
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches('/');
        let err = fetcher
            .fetch(&format!("http://[::1]:{port}/"))
            .unwrap_err();
        assert!(err.contains("blocked non-public address ::1"), "{err}");
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn fetch_uses_resolver_for_domain_names_and_rejects_loopback_domain() {
        let (base, count) = serve(|_, _, stream| {
            write_all(stream, &http_response("200 OK", &[], b"via-localhost"));
        });
        let port = base
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches('/');
        let localhost = format!("http://localhost:{port}/x");
        let mut production = Fetcher::new(FetchPolicy::production());
        let err = production.fetch(&localhost).unwrap_err();
        assert!(
            err.contains("blocked non-public address") || err.contains("host not found"),
            "{err}"
        );
        assert_eq!(count.load(Ordering::SeqCst), 0);

        let mut test_fetcher = Fetcher::new(test_policy());
        let fetched = test_fetcher.fetch(&localhost).unwrap();
        assert_eq!(fetched.bytes.as_slice(), b"via-localhost");
    }

    #[test]
    fn empty_and_oversized_bodies_are_rejected() {
        let (base, _count) = serve(|request, _, stream| {
            let path = req_path(request);
            match path.as_str() {
                "/empty" => write_all(
                    stream,
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                ),
                "/chunked-empty" => write_all(stream, &chunked_response(&[])),
                "/exact" => write_all(
                    stream,
                    &http_response("200 OK", &[], &vec![b'e'; 64]),
                ),
                "/over-cl" => write_all(
                    stream,
                    &http_response("200 OK", &[], &vec![b'o'; 65]),
                ),
                "/over-chunked" => write_all(
                    stream,
                    &chunked_response(&[&[b'c'; 40], &[b'd'; 25]]),
                ),
                "/chunked-exact" => write_all(
                    stream,
                    &chunked_response(&[&[b'x'; 30], &[b'y'; 34]]),
                ),
                _ => write_all(stream, &http_response("404 Not Found", &[], b"")),
            }
        });
        let mut policy = test_policy();
        policy.max_bytes = 64;
        let mut fetcher = Fetcher::new(policy);

        let fetched = fetcher.fetch(&format!("{base}exact")).unwrap();
        assert_eq!(fetched.bytes.len(), 64);
        let fetched = fetcher.fetch(&format!("{base}chunked-exact")).unwrap();
        assert_eq!(fetched.bytes.len(), 64);
        assert_eq!(&fetched.bytes[..30], &[b'x'; 30]);

        let err = fetcher.fetch(&format!("{base}over-cl?token=secret")).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");
        let err = fetcher
            .fetch(&format!("{base}over-chunked?token=secret"))
            .unwrap_err();
        assert!(
            err.contains("exceeds") || err.contains("limit"),
            "{err}"
        );
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");

        let err = fetcher.fetch(&format!("{base}empty")).unwrap_err();
        assert!(err.contains("empty response"), "{err}");
        let err = fetcher.fetch(&format!("{base}chunked-empty")).unwrap_err();
        assert!(err.contains("empty response"), "{err}");

        // Early Content-Length rejection skips reading the body.
        let before = Instant::now();
        let err = fetcher
            .fetch(&format!("{base}over-cl?x=1"))
            .unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        assert!(before.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn slow_body_and_slow_response_time_out_with_short_policy() {
        let (base, _count) = serve(|request, _, stream| {
            let path = req_path(request);
            match path.as_str() {
                "/slow-body" => {
                    write_all(
                        stream,
                        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nx",
                    );
                    thread::sleep(Duration::from_millis(450));
                    write_all(stream, b"0123456789");
                }
                "/slow-head" => {
                    thread::sleep(Duration::from_millis(350));
                    write_all(stream, &http_response("200 OK", &[], b"late"));
                }
                _ => write_all(stream, &http_response("404 Not Found", &[], b"")),
            }
        });
        let mut policy = test_policy();
        policy.timeout = Duration::from_millis(180);
        let mut fetcher = Fetcher::new(policy);

        let started = Instant::now();
        let err = fetcher.fetch(&format!("{base}slow-body?token=secret")).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "slow body took {:?}",
            started.elapsed()
        );

        let mut short_policy = test_policy();
        short_policy.timeout = Duration::from_millis(120);
        let mut short_fetcher = Fetcher::new(short_policy);
        let started = Instant::now();
        let err = short_fetcher.fetch(&format!("{base}slow-head")).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "slow response took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn redirects_follow_three_hops_and_reject_fourth() {
        let (base, count) = serve(|request, _, stream| match req_path(request).as_str() {
            "/r1" => write_all(
                stream,
                &http_response("302 Found", &[("Location", "/r2")], b""),
            ),
            "/r2" => write_all(
                stream,
                &http_response("301 Moved Permanently", &[("Location", "/r3")], b""),
            ),
            "/r3" => write_all(
                stream,
                &http_response("307 Temporary Redirect", &[("Location", "/ok")], b""),
            ),
            "/ok" => write_all(
                stream,
                &http_response(
                    "200 OK",
                    &[("Content-Type", "image/webp")],
                    b"redirected",
                ),
            ),
            "/x0" => write_all(
                stream,
                &http_response("302 Found", &[("Location", "/x1")], b""),
            ),
            "/x1" => write_all(
                stream,
                &http_response("302 Found", &[("Location", "/x2")], b""),
            ),
            "/x2" => write_all(
                stream,
                &http_response("302 Found", &[("Location", "/x3")], b""),
            ),
            "/x3" => write_all(
                stream,
                &http_response("308 Permanent Redirect", &[("Location", "/ok")], b""),
            ),
            _ => write_all(stream, &http_response("404 Not Found", &[], b"")),
        });
        let mut fetcher = Fetcher::new(test_policy());
        let fetched = fetcher.fetch(&format!("{base}r1")).unwrap();
        assert_eq!(fetched.bytes.as_slice(), b"redirected");
        assert_eq!(fetched.final_url, format!("{base}ok"));
        assert_eq!(fetched.content_type.as_deref(), Some("image/webp"));
        assert_eq!(fetched.version, 1);
        assert_eq!(count.load(Ordering::SeqCst), 4);

        let err = fetcher.fetch(&format!("{base}x0")).unwrap_err();
        assert!(err.contains("too many redirects"), "{err}");
        assert_eq!(count.load(Ordering::SeqCst), 8);
    }

    #[test]
    fn redirect_errors_are_redacted_and_private_targets_blocked() {
        let (base, count) = serve(|request, _, stream| match req_path(request).as_str() {
            "/private" => write_all(
                stream,
                &http_response(
                    "302 Found",
                    &[(
                        "Location",
                        "http://169.254.169.254/latest/meta-data?token=secret",
                    )],
                    b"",
                ),
            ),
            "/missing" => write_all(stream, &http_response("302 Found", &[], b"")),
            "/loop-a" => write_all(
                stream,
                &http_response("302 Found", &[("Location", "/loop-b")], b""),
            ),
            "/loop-b" => write_all(
                stream,
                &http_response("302 Found", &[("Location", "/loop-a")], b""),
            ),
            "/file" => write_all(
                stream,
                &http_response("302 Found", &[("Location", "file:///etc/passwd?x=1")], b""),
            ),
            "/creds" => write_all(
                stream,
                &http_response(
                    "302 Found",
                    &[("Location", "http://user:pass@127.0.0.1/ok?token=secret")],
                    b"",
                ),
            ),
            "/ok" => write_all(stream, &http_response("200 OK", &[], b"unexpected")),
            _ => write_all(stream, &http_response("404 Not Found", &[], b"")),
        });
        let mut fetcher = Fetcher::new(test_policy());

        let err = fetcher.fetch(&format!("{base}private")).unwrap_err();
        assert!(
            err.contains("refused redirect") && err.contains("blocked non-public address 169.254.169.254"),
            "{err}"
        );
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");

        let err = fetcher.fetch(&format!("{base}missing")).unwrap_err();
        assert!(err.contains("missing Location"), "{err}");

        let err = fetcher.fetch(&format!("{base}loop-a")).unwrap_err();
        assert!(err.contains("redirect loop"), "{err}");

        let err = fetcher.fetch(&format!("{base}file?token=secret")).unwrap_err();
        assert!(err.contains("refused redirect") && err.contains("scheme"), "{err}");
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");

        let err = fetcher.fetch(&format!("{base}creds")).unwrap_err();
        assert!(err.contains("refused redirect") && err.contains("credentials"), "{err}");
        assert!(!err.contains("pass") && !err.contains("token") && !err.contains("secret"), "{err}");

        // /ok was never reached; the loop made two requests.
        assert_eq!(count.load(Ordering::SeqCst), 6);
    }

    #[test]
    fn total_deadline_is_shared_across_redirect_hops() {
        let (base, _count) = serve(|request, _, stream| match req_path(request).as_str() {
            "/a" => {
                thread::sleep(Duration::from_millis(250));
                write_all(
                    stream,
                    &http_response("302 Found", &[("Location", "/b")], b""),
                );
            }
            "/b" => {
                thread::sleep(Duration::from_millis(250));
                write_all(
                    stream,
                    &http_response("302 Found", &[("Location", "/c")], b""),
                );
            }
            "/c" => write_all(stream, &http_response("200 OK", &[], b"done")),
            _ => write_all(stream, &http_response("404 Not Found", &[], b"")),
        });
        let mut policy = test_policy();
        policy.timeout = Duration::from_millis(380);
        let mut fetcher = Fetcher::new(policy);
        let started = Instant::now();
        let err = fetcher.fetch(&format!("{base}a")).unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(800), "elapsed {elapsed:?}");
    }

    #[test]
    fn status_errors_redact_query_and_are_not_cached() {
        let (base, count) = serve(|request, _, stream| {
            let path = req_path(request);
            match path.as_str() {
                "/missing" => write_all(stream, &http_response("404 Not Found", &[], b"")),
                "/broken" => write_all(
                    stream,
                    &http_response("500 Internal Server Error", &[], b""),
                ),
                _ => write_all(stream, &http_response("200 OK", &[], b"ok")),
            }
        });
        let mut fetcher = Fetcher::new(test_policy());
        for _ in 0..2 {
            let err = fetcher
                .fetch(&format!("{base}missing?token=secret"))
                .unwrap_err();
            assert!(err.contains("HTTP 404"), "{err}");
            assert!(err.contains("/missing"), "{err}");
            assert!(!err.contains("token") && !err.contains("secret"), "{err}");
        }
        let err = fetcher
            .fetch(&format!("{base}broken?token=secret"))
            .unwrap_err();
        assert!(err.contains("HTTP 500"), "{err}");
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn cache_hit_returns_same_arc_and_version_without_server_hit() {
        let (base, count) = serve(|_, _, stream| {
            write_all(
                stream,
                &http_response(
                    "200 OK",
                    &[("Cache-Control", "max-age=60")],
                    b"cached-bytes",
                ),
            );
        });
        let mut fetcher = Fetcher::new(test_policy());
        let first = fetcher.fetch(&format!("{base}img?x=1")).unwrap();
        let second = fetcher
            .fetch(&format!("{base}img?x=1#fragment"))
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.version, second.version);
        assert_eq!(second.bytes.as_slice(), b"cached-bytes");
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cache_ttl_expires_and_versions_increase() {
        let (base, count) = serve(|_, _, stream| {
            write_all(stream, &http_response("200 OK", &[], b"ttl-bytes"));
        });
        let mut policy = test_policy();
        policy.cache_ttl = Duration::from_millis(90);
        let mut fetcher = Fetcher::new(policy);
        let url = format!("{base}ttl");
        let first = fetcher.fetch(&url).unwrap();
        let hit = fetcher.fetch(&url).unwrap();
        assert_eq!(hit.version, first.version);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        thread::sleep(Duration::from_millis(170));
        let refreshed = fetcher.fetch(&url).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2);
        assert!(refreshed.version > first.version);
    }

    #[test]
    fn cache_honors_max_age_clamp_and_no_store_no_cache() {
        let policy = FetchPolicy::production();
        let mut headers = HeaderMap::new();
        assert_eq!(compute_cache_ttl(&headers, &policy), Some(Duration::from_secs(300)));
        headers.insert(CACHE_CONTROL, "public, max-age=120".parse().unwrap());
        assert_eq!(compute_cache_ttl(&headers, &policy), Some(Duration::from_secs(120)));
        headers.insert(CACHE_CONTROL, "max-age=99999".parse().unwrap());
        assert_eq!(compute_cache_ttl(&headers, &policy), Some(Duration::from_secs(3600)));
        headers.insert(CACHE_CONTROL, "max-age=0".parse().unwrap());
        assert_eq!(compute_cache_ttl(&headers, &policy), None);
        headers.insert(CACHE_CONTROL, "no-store".parse().unwrap());
        assert_eq!(compute_cache_ttl(&headers, &policy), None);
        headers.insert(CACHE_CONTROL, "max-age=60, no-cache".parse().unwrap());
        assert_eq!(compute_cache_ttl(&headers, &policy), None);

        let (base, counts) = {
            let a = Arc::new(AtomicUsize::new(0));
            let b = Arc::new(AtomicUsize::new(0));
            let c = Arc::new(AtomicUsize::new(0));
            let a2 = a.clone();
            let b2 = b.clone();
            let c2 = c.clone();
            let (base, _) = serve(move |request, _, stream| match req_path(request).as_str() {
                "/store" => {
                    a2.fetch_add(1, Ordering::SeqCst);
                    write_all(
                        stream,
                        &http_response(
                            "200 OK",
                            &[("Cache-Control", "max-age=2")],
                            b"store",
                        ),
                    );
                }
                "/no-store" => {
                    b2.fetch_add(1, Ordering::SeqCst);
                    write_all(
                        stream,
                        &http_response(
                            "200 OK",
                            &[("Cache-Control", "no-store")],
                            b"nostore",
                        ),
                    );
                }
                "/no-cache" => {
                    c2.fetch_add(1, Ordering::SeqCst);
                    write_all(
                        stream,
                        &http_response(
                            "200 OK",
                            &[("Cache-Control", "no-cache")],
                            b"nocache",
                        ),
                    );
                }
                _ => write_all(stream, &http_response("404 Not Found", &[], b"")),
            });
            (base, (a, b, c))
        };
        let mut policy = test_policy();
        policy.cache_ttl = Duration::from_millis(60);
        let mut fetcher = Fetcher::new(policy);
        // max-age overrides the short policy TTL.
        let first = fetcher.fetch(&format!("{base}store")).unwrap();
        thread::sleep(Duration::from_millis(120));
        let hit = fetcher.fetch(&format!("{base}store")).unwrap();
        assert_eq!(hit.version, first.version);
        assert_eq!(counts.0.load(Ordering::SeqCst), 1);

        let a = fetcher.fetch(&format!("{base}no-store")).unwrap();
        let b = fetcher.fetch(&format!("{base}no-store")).unwrap();
        assert!(b.version > a.version);
        assert_eq!(counts.1.load(Ordering::SeqCst), 2);
        let a = fetcher.fetch(&format!("{base}no-cache")).unwrap();
        let b = fetcher.fetch(&format!("{base}no-cache")).unwrap();
        assert!(b.version > a.version);
        assert_eq!(counts.2.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn cache_lru_stays_within_byte_bound_and_evicts_least_recent() {
        let counters: Arc<[AtomicUsize; 3]> =
            Arc::new([AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)]);
        let server_counters = counters.clone();
        let (base, _) = serve(move |request, _, stream| {
            let index = match req_path(request).as_str() {
                "/a" => 0,
                "/b" => 1,
                "/c" => 2,
                _ => 9,
            };
            if index < 3 {
                server_counters[index].fetch_add(1, Ordering::SeqCst);
            }
            write_all(
                stream,
                &http_response(
                    "200 OK",
                    &[("Cache-Control", "max-age=60")],
                    &[b'z'; 40],
                ),
            );
        });
        let mut policy = test_policy();
        policy.cache_bytes = 90;
        let mut fetcher = Fetcher::new(policy);
        let url_a = format!("{base}a");
        let url_b = format!("{base}b");
        let url_c = format!("{base}c");
        let a = fetcher.fetch(&url_a).unwrap();
        assert_eq!(a.version, 1);
        let b = fetcher.fetch(&url_b).unwrap();
        assert_eq!(b.version, 2);
        assert_eq!(fetcher.cache.entries.len(), 2);
        assert!(fetcher.cache.total <= 90);

        // Touch A so B becomes the least recently used entry.
        let a_hit = fetcher.fetch(&url_a).unwrap();
        assert!(Arc::ptr_eq(&a, &a_hit));
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);

        let c = fetcher.fetch(&url_c).unwrap();
        assert_eq!(c.version, 3);
        assert_eq!(fetcher.cache.entries.len(), 2);
        assert!(fetcher.cache.total <= 90);
        assert!(fetcher.cache.entries.contains_key(&url_a));
        assert!(!fetcher.cache.entries.contains_key(&url_b));
        assert!(fetcher.cache.entries.contains_key(&url_c));

        // Touch A again so B's insertion evicts C rather than A.
        let _ = fetcher.fetch(&url_a).unwrap();
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
        let b_refetch = fetcher.fetch(&url_b).unwrap();
        assert!(b_refetch.version > c.version);
        assert_eq!(counters[1].load(Ordering::SeqCst), 2);
        let _ = fetcher.fetch(&url_a).unwrap();
        assert_eq!(counters[0].load(Ordering::SeqCst), 1);
    }

    #[test]
    fn worker_fetch_returns_outcome_fields_and_tracks_pending() {
        let _guard = lock_worker();
        let (base, _count) = serve(|_, _, stream| {
            write_all(
                stream,
                &http_response(
                    "200 OK",
                    &[("Content-Type", "image/png")],
                    b"worker-bytes",
                ),
            );
        });
        let id = block_id("happy");
        let epoch = register(&id);
        let mut jobs = FetchJobs::new(epoch);
        let url = format!("{base}pic.png?x=1");
        let seq = jobs.submit(&id, 42, &url).unwrap();
        assert_eq!(jobs.pending(), 1);
        let outcomes = wait_results(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        let outcome = &outcomes[0];
        assert_eq!(outcome.epoch, epoch);
        assert_eq!(outcome.seq, seq);
        assert_eq!(outcome.request_id, 42);
        assert_eq!(outcome.url, url);
        let fetched = outcome.result.as_ref().unwrap();
        assert_eq!(fetched.bytes.as_slice(), b"worker-bytes");
        assert_eq!(fetched.final_url, url);
        assert_eq!(fetched.content_type.as_deref(), Some("image/png"));
        assert!(fetched.version >= 1);
        jobs.finish();
        assert_eq!(jobs.pending(), 0);
        unregister(&id);
    }

    #[test]
    fn worker_returns_error_outcomes_without_query_leaks() {
        let _guard = lock_worker();
        let id = block_id("errors");
        let epoch = register(&id);
        let mut jobs = FetchJobs::new(epoch);
        let bad = "file:///etc/passwd?token=secret";
        let seq = jobs.submit(&id, 7, bad).unwrap();
        let outcomes = wait_results(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, seq);
        assert_eq!(outcomes[0].request_id, 7);
        assert_eq!(outcomes[0].url, "file:///etc/passwd");
        let err = outcomes[0].result.as_ref().unwrap_err();
        assert!(err.contains("scheme"), "{err}");
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");
        jobs.finish();
        assert_eq!(jobs.pending(), 0);

        // Local 404 also returns an Err outcome and redacts the query.
        let (base, _count) = serve(|_, _, stream| {
            write_all(stream, &http_response("404 Not Found", &[], b""));
        });
        let seq = jobs
            .submit(&id, 8, &format!("{base}gone?token=secret"))
            .unwrap();
        let outcomes = wait_results(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, seq);
        assert_eq!(outcomes[0].request_id, 8);
        let err = outcomes[0].result.as_ref().unwrap_err();
        assert!(err.contains("HTTP 404"), "{err}");
        assert!(!err.contains("token") && !err.contains("secret"), "{err}");
        jobs.finish();
        unregister(&id);
    }

    #[test]
    fn worker_epochs_stale_jobs_and_unregister_clear_results() {
        let _guard = lock_worker();
        let id = block_id("epoch");
        let first = register(&id);
        let second = register(&id);
        assert!(second > first);
        let mut stale = FetchJobs::new(first);
        assert!(stale.submit(&id, 1, "file:///stale").is_none());
        assert_eq!(stale.pending(), 0);

        let (base, _count) = serve(|_, _, stream| {
            write_all(stream, &http_response("200 OK", &[], b"epoch-bytes"));
        });
        let mut jobs = FetchJobs::new(second);
        jobs.submit(&id, 2, &format!("{base}ok")).unwrap();
        assert_eq!(wait_results(&id, second, 1, Duration::from_secs(5)).len(), 1);
        jobs.finish();

        // Re-registering clears prior results and invalidates the old epoch.
        let third = register(&id);
        assert!(third > second);
        assert!(take_results(&id, second).is_empty());
        assert!(take_results(&id, third).is_empty());
        let mut jobs = FetchJobs::new(third);
        jobs.submit(&id, 3, &format!("{base}ok")).unwrap();
        assert_eq!(wait_results(&id, third, 1, Duration::from_secs(5)).len(), 1);
        jobs.finish();

        // Unregistering clears results and rejects new work.
        unregister(&id);
        assert!(take_results(&id, third).is_empty());
        let mut gone = FetchJobs::new(third);
        assert!(gone.submit(&id, 4, &format!("{base}ok")).is_none());
        assert_eq!(gone.pending(), 0);
    }

    #[test]
    fn worker_unregister_and_reregister_during_processing_suppress_outcome() {
        let _guard = lock_worker();
        let (base, _count) = serve(|_, _, stream| {
            write_all(stream, &http_response("200 OK", &[], b"late"));
        });

        // Unregister while the job is being processed.
        let id = block_id("unregister-hook");
        let epoch = register(&id);
        test_hook::install(&id, epoch, {
            let id = id.clone();
            move || unregister(&id)
        });
        let mut jobs = FetchJobs::new(epoch);
        jobs.submit(&id, 1, &format!("{base}late")).unwrap();
        wait_until("worker idle after unregister", Duration::from_secs(5), worker_idle);
        assert_eq!(result_count(&id), 0);
        assert!(take_results(&id, epoch).is_empty());
        let fresh = register(&id);
        assert!(take_results(&id, fresh).is_empty());
        unregister(&id);

        // Re-register (new epoch) while the old job is being processed.
        let id = block_id("stale-hook");
        let epoch = register(&id);
        let new_epoch = Arc::new(StdMutex::new(0u64));
        let new_epoch_hook = new_epoch.clone();
        test_hook::install(&id, epoch, {
            let id = id.clone();
            move || {
                *new_epoch_hook.lock().unwrap() = register(&id);
            }
        });
        let mut jobs = FetchJobs::new(epoch);
        jobs.submit(&id, 1, &format!("{base}late")).unwrap();
        wait_until("worker idle after re-register", Duration::from_secs(5), worker_idle);
        let new_epoch = *new_epoch.lock().unwrap();
        assert!(new_epoch > epoch);
        assert!(take_results(&id, epoch).is_empty());
        assert!(take_results(&id, new_epoch).is_empty());
        assert_eq!(result_count(&id), 0);
        unregister(&id);
    }

    #[test]
    fn worker_queue_cap_pending_cap_and_recovery() {
        let _guard = lock_worker();
        wait_until("worker idle before queue test", Duration::from_secs(5), worker_idle);
        let id_a = block_id("queue-a");
        let id_b = block_id("queue-b");
        let id_c = block_id("queue-c");
        let epoch_a = register(&id_a);
        let epoch_b = register(&id_b);
        let epoch_c = register(&id_c);

        let entered = Arc::new((StdMutex::new(false), Condvar::new()));
        let release = Arc::new((StdMutex::new(false), Condvar::new()));
        {
            let entered = entered.clone();
            let release = release.clone();
            test_hook::install(&id_a, epoch_a, move || {
                let (lock, ready) = &*entered;
                *lock.lock().unwrap() = true;
                ready.notify_all();
                let (lock, ready) = &*release;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = ready.wait(released).unwrap();
                }
            });
        }
        let mut jobs_a = FetchJobs::new(epoch_a);
        jobs_a.submit(&id_a, 0, "file:///queue/a0").unwrap();
        {
            let (lock, ready) = &*entered;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut state = lock.lock().unwrap();
            while !*state {
                let now = Instant::now();
                assert!(now < deadline, "worker never entered hook");
                let (next, timeout) = ready.wait_timeout(state, deadline - now).unwrap();
                state = next;
                if timeout.timed_out() {
                    break;
                }
            }
            assert!(*state, "worker never entered hook");
        }
        for i in 1..MAX_FETCH_PENDING_PER_BLOCK {
            assert!(jobs_a.submit(&id_a, i as u64, "file:///queue/a").is_some());
        }
        assert_eq!(jobs_a.pending(), MAX_FETCH_PENDING_PER_BLOCK);
        assert!(jobs_a.submit(&id_a, 99, "file:///queue/a-extra").is_none());
        assert_eq!(jobs_a.pending(), MAX_FETCH_PENDING_PER_BLOCK);

        let mut jobs_b = FetchJobs::new(epoch_b);
        for i in 0..MAX_FETCH_PENDING_PER_BLOCK {
            assert!(jobs_b.submit(&id_b, i as u64, "file:///queue/b").is_some());
        }
        assert_eq!(jobs_b.pending(), MAX_FETCH_PENDING_PER_BLOCK);

        let mut jobs_c = FetchJobs::new(epoch_c);
        assert!(jobs_c.submit(&id_c, 0, "file:///queue/c0").is_some());
        assert_eq!(jobs_c.pending(), 1);
        // The queue is now full (16 entries: 7 from A, 8 from B, 1 from C).
        assert_eq!(state().queue.len(), QUEUE_CAP);
        assert!(jobs_c.submit(&id_c, 1, "file:///queue/c1").is_none());
        assert_eq!(jobs_c.pending(), 1);

        {
            let (lock, ready) = &*release;
            *lock.lock().unwrap() = true;
            ready.notify_all();
        }
        unregister(&id_a);
        unregister(&id_b);
        unregister(&id_c);
        wait_until("worker idle after queue test", Duration::from_secs(5), worker_idle);
        assert_eq!(state().queue.len(), 0);
    }

    #[test]
    fn worker_panic_is_caught_and_worker_recovers() {
        let _guard = lock_worker();
        let id = block_id("panic");
        let epoch = register(&id);
        test_hook::install(&id, epoch, || panic!("fetch test panic"));
        let mut jobs = FetchJobs::new(epoch);
        let seq = jobs.submit(&id, 1, "file:///panic").unwrap();
        let outcomes = wait_results(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, seq);
        let err = outcomes[0].result.as_ref().unwrap_err();
        assert!(err.contains("panicked") && err.contains("fetch test panic"), "{err}");
        jobs.finish();
        assert_eq!(jobs.pending(), 0);

        let (base, _count) = serve(|_, _, stream| {
            write_all(stream, &http_response("200 OK", &[], b"after-panic"));
        });
        let seq = jobs.submit(&id, 2, &format!("{base}ok")).unwrap();
        let outcomes = wait_results(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].seq, seq);
        assert_eq!(
            outcomes[0].result.as_ref().unwrap().bytes.as_slice(),
            b"after-panic"
        );
        jobs.finish();
        unregister(&id);
    }

    #[test]
    fn worker_result_overflow_is_rejected_before_accept() {
        let _guard = lock_worker();
        let id = block_id("results");
        let epoch = register(&id);
        let mut jobs = FetchJobs::new(epoch);
        for i in 0..MAX_RESULTS_PER_BLOCK {
            let url = format!("file:///overflow/{i}");
            let seq = jobs
                .submit(&id, i as u64, &url)
                .unwrap_or_else(|| panic!("request {i} unexpectedly rejected"));
            assert!(seq > 0);
            wait_until(
                "overflow result stored",
                Duration::from_secs(5),
                || result_count(&id) == i + 1,
            );
            jobs.finish();
        }
        assert_eq!(jobs.pending(), 0);
        assert_eq!(result_count(&id), MAX_RESULTS_PER_BLOCK);

        // Result map is full: reject before accepting, without leaking pending.
        assert!(jobs.submit(&id, 999, "file:///overflow/full").is_none());
        assert_eq!(jobs.pending(), 0);

        let drained = take_results(&id, epoch);
        assert_eq!(drained.len(), MAX_RESULTS_PER_BLOCK);
        assert_eq!(result_count(&id), 0);

        // After draining, new requests are accepted again.
        assert!(jobs.submit(&id, 1000, "file:///overflow/ok").is_some());
        assert_eq!(jobs.pending(), 1);
        let outcomes = wait_results(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        jobs.finish();
        unregister(&id);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn worker_thread_is_named_rex_anix_fetch() {
        let _guard = lock_worker();
        let id = block_id("thread-name");
        let epoch = register(&id);
        let mut jobs = FetchJobs::new(epoch);
        jobs.submit(&id, 1, "file:///thread-name").unwrap();
        let outcomes = wait_results(&id, epoch, 1, Duration::from_secs(5));
        assert_eq!(outcomes.len(), 1);
        jobs.finish();

        let mut found = false;
        if let Ok(entries) = std::fs::read_dir("/proc/self/task") {
            for entry in entries.flatten() {
                if let Ok(comm) = std::fs::read_to_string(entry.path().join("comm")) {
                    if comm.trim() == "rex-anix-fetch" {
                        found = true;
                        break;
                    }
                }
            }
        }
        assert!(found, "rex-anix-fetch worker thread not found");
        unregister(&id);
    }
}
