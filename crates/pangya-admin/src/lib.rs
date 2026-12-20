#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Authenticated operator admin API, mounted on the existing `[http]` listener.
//!
//! This is the first *mutating* HTTP surface in the project, so three rules are structural
//! rather than conventional.
//!
//! *Authority comes from the same accounts the game uses.* An operator signs in with the
//! credentials a player signs in with, and `accounts.role` decides whether that is enough.
//! There is no second identity system and no second credential policy to keep correct.
//!
//! *Every mutation is audited.* Handlers write one `admin_audit_events` row per action, and a
//! mutation that cannot be audited is not performed.
//!
//! *Machine readers get only what they read.* The desktop shot calculator polls a player's
//! live hole and loadout with a long-lived `Authorization: Bearer` token configured as its
//! SHA-256 digest. That token reaches those two `GET` routes and nothing else; every other
//! route answers only a session cookie. See [`ReaderToken`].
//!
//! *Failures are uniform at the boundary.* A wrong password, an unknown username, a
//! non-admin account and a banned account all produce the same response, so this cannot be
//! turned into an account-enumeration oracle.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Json, Router,
    extract::{FromRequestParts, Request, State},
    http::{StatusCode, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use pangya_domain::{
    AccountId, AccountRepository, AccountRole, AdminPage, AdminRepository, AdminSession,
    NewAdminAuditEvent, RepositoryError, SourceAddressPrefix,
};
use pangya_login::{BoundedCredentialExecutor, FixedWindowLimiter, RateDecision};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

mod accounts;
mod audit;
mod auth;
mod builder;
mod card_slots;
mod catalog;
mod inventory;
mod item_details;
mod live;
mod loadout;
mod preview;
mod publish;
mod ranges;
mod server_status;
pub mod session;
mod shop;

pub use auth::LoginRequest;
pub use loadout::LoadoutRepository;

/// Path every route in this crate is mounted under.
pub const ADMIN_PREFIX: &str = "/admin/v1";
/// Name of the session cookie.
pub const SESSION_COOKIE: &str = "pangya_admin_session";
/// Bounded key storage for the sign-in rate limiter.
const LOGIN_LIMITER_CAPACITY: usize = 1024;

/// The repository surface an admin handler needs.
///
/// Two traits rather than one because the split is meaningful: `AccountRepository` is the
/// gameplay contract — its `grant_balance` and `set_status` already take the right locks and
/// write the right audit rows — and `AdminRepository` adds only what the console needs on top.
/// Handlers reach for the gameplay method whenever one exists, so an operator action and the
/// equivalent in-game action cannot drift apart.
pub trait AdminSurface: AdminRepository + AccountRepository {}

impl<T: AdminRepository + AccountRepository> AdminSurface for T {}

/// Validated admin API policy.
#[derive(Clone, Copy, Debug)]
pub struct AdminApiConfig {
    /// How long an issued session remains valid.
    pub session_lifetime: Duration,
    /// Sign-in attempts permitted per source prefix per window.
    pub logins_per_window: u32,
    /// Sign-in rate window.
    pub rate_window: Duration,
    /// The read-only machine token's digest, when one is configured.
    pub reader_token: Option<ReaderToken>,
}

/// The SHA-256 digest of the long-lived read-only bearer token.
///
/// Only the digest is configured, so the token itself never sits in a config file or an
/// environment dump, and it is never logged: formatting prints nothing of it. A request
/// presenting it reaches the read-only routes [`router`] lists for readers, and nothing else.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct ReaderToken([u8; 32]);

impl ReaderToken {
    /// A token digest from its 64-character hexadecimal form.
    #[must_use]
    pub fn from_hex(hex: &str) -> Option<Self> {
        let hex = hex.trim().as_bytes();
        if hex.len() != 64 || !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let mut digest = [0_u8; 32];
        let (pairs, _) = hex.as_chunks::<2>();
        for (byte, pair) in digest.iter_mut().zip(pairs) {
            let text = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(text, 16).ok()?;
        }
        Some(Self(digest))
    }

    /// Whether a presented token hashes to this digest, compared in constant time.
    fn admits(self, presented: &str) -> bool {
        let digest: [u8; 32] = Sha256::digest(presented.as_bytes()).into();
        bool::from(digest.ct_eq(&self.0))
    }
}

impl std::fmt::Debug for ReaderToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ReaderToken([REDACTED])")
    }
}

/// Shared state for every admin handler.
#[derive(Clone)]
pub struct AdminState {
    repository: Arc<dyn AdminSurface>,
    credentials: Arc<BoundedCredentialExecutor>,
    /// The immutable catalog, present only when `[game]` is enabled.
    catalog: Option<pangya_data::Catalog>,
    /// Publishes overlay snapshots to live game connections. Absent when `[game]` is off.
    shop_overlay: Option<Arc<tokio::sync::watch::Sender<pangya_domain::ShopOverlay>>>,
    /// Readiness and liveness, shared with the health router.
    health: Option<Arc<pangya_observability::HealthState>>,
    /// The same counters `/metrics` renders.
    metrics: Option<Arc<pangya_observability::M2Metrics>>,
    config: AdminApiConfig,
    logins: Arc<FixedWindowLimiter<SourceAddressPrefix>>,
    /// Each player's current hole, published by the game service. Absent when `[game]` is off.
    live_board: Option<pangya_domain::LiveBoard>,
    /// Player state for the read-only loadout. Absent when `[game]` is off.
    players: Option<Arc<dyn LoadoutRepository>>,
    /// Whether an account has a game connection. Absent when `[game]` is off.
    presence: Option<Presence>,
}

/// Answers whether an account is connected to the game service right now.
///
/// The character builder refuses to edit a connected player: the game holds that player's
/// equipment in its session and would overwrite or ignore the change.
pub type Presence = Arc<dyn Fn(AccountId) -> bool + Send + Sync>;

impl AdminState {
    /// Builds shared state from composed dependencies.
    #[must_use]
    pub fn new(
        repository: Arc<dyn AdminSurface>,
        credentials: Arc<BoundedCredentialExecutor>,
        catalog: Option<pangya_data::Catalog>,
        shop_overlay: Option<Arc<tokio::sync::watch::Sender<pangya_domain::ShopOverlay>>>,
        health: Option<Arc<pangya_observability::HealthState>>,
        metrics: Option<Arc<pangya_observability::M2Metrics>>,
        config: AdminApiConfig,
    ) -> Self {
        let logins = Arc::new(FixedWindowLimiter::new(
            LOGIN_LIMITER_CAPACITY,
            config.logins_per_window,
            config.rate_window,
        ));
        Self {
            repository,
            credentials,
            catalog,
            shop_overlay,
            health,
            metrics,
            config,
            logins,
            live_board: None,
            players: None,
            presence: None,
        }
    }

    /// Reads players' equipment for the loadout endpoint.
    #[must_use]
    pub fn with_players(mut self, players: Arc<dyn LoadoutRepository>) -> Self {
        self.players = Some(players);
        self
    }

    /// Tells the character builder which players are connected.
    #[must_use]
    pub fn with_presence(mut self, presence: Presence) -> Self {
        self.presence = Some(presence);
        self
    }

    /// Reads players' current holes from the game service's live board.
    #[must_use]
    pub fn with_live_board(mut self, board: pangya_domain::LiveBoard) -> Self {
        self.live_board = Some(board);
        self
    }
}

impl std::fmt::Debug for AdminState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdminState")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Builds the authenticated admin router.
///
/// Sign-in and sign-out are outside the authentication layer; everything else is behind it.
pub fn router(state: AdminState) -> Router {
    // The only routes the read-only machine token reaches. Each is a `GET` that reads and
    // writes nothing; a mutating method on these paths falls through to 405.
    let readable = Router::new()
        .route("/accounts/{id}/live", get(live::live))
        .route("/accounts/{id}/loadout", get(loadout::loadout))
        .route_layer(middleware::from_fn_with_state(state.clone(), read_layer));
    let authenticated = Router::new()
        .route("/auth/me", get(auth::me))
        .route("/audit", get(audit::list))
        .route("/accounts", get(accounts::list))
        .route(
            "/accounts/{id}",
            get(accounts::detail).patch(accounts::patch),
        )
        .route("/accounts/{id}/ledger", get(accounts::ledger))
        .route("/accounts/{id}/matches", get(accounts::matches))
        .route("/accounts/{id}/balance", post(accounts::balance))
        .route("/accounts/{id}/password", post(accounts::password))
        .route("/catalog", get(catalog::list))
        .route("/catalog/meta", get(catalog::meta))
        .route("/shop", get(shop::list))
        // Registered before `/shop/{type_id}` reads as an ordering dependency but is not one:
        // axum matches static segments ahead of captures regardless of order.
        .route("/shop/preview", get(preview::preview))
        .route("/shop/publish", get(publish::status).post(publish::enqueue))
        .route("/shop/publish/document", get(publish::document))
        .route("/shop/publish/claim", post(publish::claim))
        .route("/shop/publish/{id}/finish", post(publish::finish))
        .route("/shop/{type_id}", put(shop::put).delete(shop::delete))
        .route("/card-slots", get(card_slots::list))
        .route(
            "/card-slots/{type_id}",
            get(card_slots::read)
                .put(card_slots::put)
                .delete(card_slots::delete),
        )
        .route("/accounts/{id}/inventory", post(inventory::grant))
        .route(
            "/accounts/{id}/inventory/{item_id}",
            patch(inventory::patch).delete(inventory::delete),
        )
        .route(
            "/accounts/{id}/characters",
            post(inventory::grant_character),
        )
        .route("/accounts/{id}/equipment", put(inventory::set_equipment))
        .route("/accounts/{id}/builder", get(builder::read))
        .route("/accounts/{id}/builder/preview", post(builder::preview))
        .route(
            "/accounts/{id}/builder/equipment",
            put(builder::set_equipment),
        )
        .route(
            "/accounts/{id}/builder/characters/{character_id}",
            put(builder::set_character),
        )
        .route(
            "/accounts/{id}/builder/clubs/{inventory_id}",
            put(builder::set_club),
        )
        .route("/server/status", get(server_status::status))
        .route("/leaderboard", get(server_status::leaderboard))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            authenticate_layer,
        ));
    Router::new()
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .merge(readable)
        .merge(authenticated)
        .with_state(state)
}

/// A uniform admin API failure.
///
/// Variants map to status codes and to a stable machine-readable `error` string. They
/// deliberately do not carry repository detail: an operator UI needs to know that something
/// was refused and why in broad terms, not which constraint fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdminError {
    /// Credentials were absent, malformed, expired, or insufficient.
    Unauthorized,
    /// Request shape or values violated policy.
    BadRequest(&'static str),
    /// The addressed record does not exist.
    NotFound,
    /// The request was refused by a domain rule.
    Conflict(&'static str),
    /// Too many attempts from this source.
    RateLimited,
    /// Persistence failed. Deliberately opaque.
    Storage,
}

impl AdminError {
    const fn parts(self) -> (StatusCode, &'static str) {
        match self {
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::BadRequest(reason) => (StatusCode::BAD_REQUEST, reason),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::Conflict(reason) => (StatusCode::CONFLICT, reason),
            Self::RateLimited => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            Self::Storage => (StatusCode::INTERNAL_SERVER_ERROR, "storage"),
        }
    }
}

impl From<RepositoryError> for AdminError {
    fn from(error: RepositoryError) -> Self {
        match error {
            RepositoryError::NotFound => Self::NotFound,
            RepositoryError::AccountInactive => Self::Conflict("account_inactive"),
            RepositoryError::DuplicateUsername => Self::Conflict("duplicate_username"),
            RepositoryError::DuplicateNickname => Self::Conflict("duplicate_nickname"),
            RepositoryError::ShopPublishInFlight => Self::Conflict("publish_in_flight"),
            _ => Self::Storage,
        }
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
}

impl IntoResponse for AdminError {
    fn into_response(self) -> Response {
        let (status, error) = self.parts();
        if matches!(self, Self::Storage) {
            // The detail stays in the log; the client is told only that it failed.
            tracing::error!(surface = "admin_api", "admin request failed in storage");
        }
        (status, Json(ErrorBody { error })).into_response()
    }
}

/// The authenticated session an admin handler runs under.
///
/// Extracting this type is what proves a handler is behind [`authenticate_layer`]: the
/// extractor reads a value the layer inserted and cannot succeed without it.
#[derive(Clone, Debug)]
pub struct Operator(pub AdminSession);

impl<S> FromRequestParts<S> for Operator
where
    S: Send + Sync,
{
    type Rejection = AdminError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Self>()
            .cloned()
            .ok_or(AdminError::Unauthorized)
    }
}

impl Operator {
    /// Returns the acting account.
    #[must_use]
    pub const fn account_id(&self) -> AccountId {
        self.0.account_id
    }
}

/// Who is reading a read-only route: a signed-in operator or the machine token.
///
/// Extracting this type proves a handler is behind [`read_layer`].
#[derive(Clone, Debug)]
pub enum Reader {
    /// A signed-in operator's session.
    Operator(AdminSession),
    /// The configured read-only token.
    Token,
}

impl<S> FromRequestParts<S> for Reader
where
    S: Send + Sync,
{
    type Rejection = AdminError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Self>()
            .cloned()
            .ok_or(AdminError::Unauthorized)
    }
}

/// The token a request presents as `Authorization: Bearer <token>`.
fn bearer_value(request: &Request) -> Option<&str> {
    let value = request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Admits a read-only route's request by the machine token or, failing that, a session.
///
/// A presented bearer that does not match is refused outright rather than falling back to
/// the cookie, so a client learns its token is wrong instead of silently riding a session.
async fn read_layer(
    State(state): State<AdminState>,
    mut request: Request,
    next: Next,
) -> Result<Response, AdminError> {
    let reader = if let Some(token) = bearer_value(&request) {
        let token_ok = state
            .config
            .reader_token
            .is_some_and(|digest| digest.admits(token));
        if !token_ok {
            return Err(AdminError::Unauthorized);
        }
        Reader::Token
    } else {
        let presented = cookie_value(&request, SESSION_COOKIE);
        Reader::Operator(resolve_session(&state, presented).await?)
    };
    request.extensions_mut().insert(reader);
    Ok(next.run(request).await)
}

/// The admin session a presented cookie names, if it is live.
async fn resolve_session(
    state: &AdminState,
    presented: Option<String>,
) -> Result<AdminSession, AdminError> {
    let presented = presented.ok_or(AdminError::Unauthorized)?;
    let parsed = session::parse(&presented).map_err(|_| AdminError::Unauthorized)?;
    let resolved = state
        .repository
        .resolve_admin_session(pangya_domain::ResolveAdminSession {
            id: parsed.id,
            digest: parsed.digest,
            now: SystemTime::now(),
        })
        .await?
        .ok_or(AdminError::Unauthorized)?;
    debug_assert_eq!(resolved.role, AccountRole::Admin);
    Ok(resolved)
}

async fn authenticate_layer(
    State(state): State<AdminState>,
    mut request: Request,
    next: Next,
) -> Result<Response, AdminError> {
    let presented = cookie_value(&request, SESSION_COOKIE);
    let resolved = resolve_session(&state, presented).await?;
    request.extensions_mut().insert(Operator(resolved));
    Ok(next.run(request).await)
}

/// Reads one cookie value from a request without pulling in a cookie-jar dependency.
///
/// Returns an owned value because the borrow cannot outlive the header while the request is
/// being mutated by the layer.
fn cookie_value(request: &Request, name: &str) -> Option<String> {
    request
        .headers()
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(key, value)| (key == name).then(|| value.to_owned()))
}

/// The peer address, when the listener was served with connection info.
///
/// An extractor rather than a bare helper so a handler cannot silently forget to look, and so
/// a listener served without `ConnectInfo` degrades to the loopback prefix instead of failing.
#[derive(Clone, Copy, Debug)]
pub struct MaybePeer(pub Option<SocketAddr>);

/// Reduces a peer address to the same privacy-minimized prefix the login path persists.
fn source_prefix(address: Option<SocketAddr>) -> SourceAddressPrefix {
    SourceAddressPrefix::from_ip(
        address.map_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), |value| {
            value.ip()
        }),
    )
}

/// Records one audit row, mapping a failure to a refusal rather than a silent success.
async fn audit(
    state: &AdminState,
    actor: AccountId,
    action: &str,
    target: Option<AccountId>,
    detail: &serde_json::Value,
) -> Result<(), AdminError> {
    debug_assert!(detail.is_object(), "audit detail must be a JSON object");
    state
        .repository
        .record_admin_audit(NewAdminAuditEvent {
            actor_account_id: actor,
            action: action.to_owned(),
            target_account_id: target,
            detail: detail.to_string(),
        })
        .await
        .map_err(AdminError::from)
}

fn admit_login(state: &AdminState, prefix: &SourceAddressPrefix) -> Result<(), AdminError> {
    match state.logins.check(prefix.clone(), Instant::now()) {
        RateDecision::Allowed => Ok(()),
        RateDecision::Limited | RateDecision::Capacity => Err(AdminError::RateLimited),
    }
}

fn page_from(limit: Option<i64>, offset: Option<i64>) -> Result<AdminPage, AdminError> {
    AdminPage::new(limit.unwrap_or(50), offset.unwrap_or(0))
        .map_err(|_| AdminError::BadRequest("invalid_page"))
}

/// Renders a timestamp as RFC 3339 UTC, the one wire format the panel parses.
fn rfc3339(value: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(value).to_rfc3339()
}

#[cfg(test)]
mod tests {
    use axum::body::Body;

    use super::*;

    /// A well-formed digest.
    const DIGEST: &str = "a3b7d1d4b1b9b0f0a8f1d51f5c0b4f1d2c6c3f0e9f6c5e8d9b8a7f6e5d4c3b2a";

    fn request(authorization: Option<&str>) -> Request {
        let mut builder = Request::builder().uri("/accounts/1/live");
        if let Some(value) = authorization {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        builder.body(Body::empty()).expect("request")
    }

    #[test]
    fn a_reader_token_digest_parses_only_as_64_hex_characters() {
        assert!(ReaderToken::from_hex(DIGEST).is_some());
        assert!(ReaderToken::from_hex(&DIGEST.to_uppercase()).is_some());
        assert!(ReaderToken::from_hex(&DIGEST[..62]).is_none());
        assert!(ReaderToken::from_hex(&format!("{}zz", &DIGEST[..62])).is_none());
        assert!(ReaderToken::from_hex(&format!("+a{}", &DIGEST[..62])).is_none());
    }

    #[test]
    fn a_reader_token_admits_only_its_own_preimage_and_never_prints() {
        let digest = hex_digest("calculator-token");
        let token = ReaderToken::from_hex(&digest).expect("digest");
        assert!(token.admits("calculator-token"));
        assert!(!token.admits("calculator-token "));
        assert!(!token.admits(""));
        assert_eq!(format!("{token:?}"), "ReaderToken([REDACTED])");
    }

    #[test]
    fn the_bearer_is_read_case_insensitively_by_scheme_only() {
        assert_eq!(bearer_value(&request(Some("Bearer abc"))), Some("abc"));
        assert_eq!(bearer_value(&request(Some("bearer abc"))), Some("abc"));
        assert_eq!(bearer_value(&request(Some("Basic abc"))), None);
        assert_eq!(bearer_value(&request(None)), None);
    }

    fn hex_digest(token: &str) -> String {
        Sha256::digest(token.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}
