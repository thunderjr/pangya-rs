//! The read-only machine token reaches the calculator's two `GET` routes and nothing else.
//!
//! The repository's pool is lazy and points nowhere: every request here is decided before
//! storage is touched, which is itself part of what is asserted.

use std::{sync::Arc, time::Duration};

use pangya_admin::{ADMIN_PREFIX, AdminApiConfig, AdminState, ReaderToken};
use pangya_domain::LiveBoard;
use pangya_login::{BoundedCredentialExecutor, CredentialPolicy};
use pangya_storage::PgRepository;
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
};

const TOKEN: &str = "calculator-reader-token";

async fn serve() -> std::net::SocketAddr {
    let digest: String = Sha256::digest(TOKEN.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    let executor = BoundedCredentialExecutor::new(
        Arc::new(CredentialPolicy::new().expect("policy")),
        1,
        Duration::from_secs(1),
        Duration::from_secs(1),
    )
    .expect("executor");
    let state = AdminState::new(
        Arc::new(PgRepository::new(pool)),
        Arc::new(executor),
        None,
        None,
        None,
        None,
        AdminApiConfig {
            session_lifetime: Duration::from_secs(3600),
            logins_per_window: 10,
            rate_window: Duration::from_secs(60),
            reader_token: ReaderToken::from_hex(&digest),
        },
    )
    .with_live_board(LiveBoard::default());
    let app = axum::Router::new().nest(ADMIN_PREFIX, pangya_admin::router(state));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    address
}

/// Sends one request and returns its status code and body.
async fn send(
    address: std::net::SocketAddr,
    method: &str,
    path: &str,
    authorization: Option<&str>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let authorization =
        authorization.map_or_else(String::new, |value| format!("Authorization: {value}\r\n"));
    let request = format!(
        "{method} {ADMIN_PREFIX}{path} HTTP/1.1\r\nHost: test\r\n{authorization}\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read");
    let status = response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("status");
    let body = response
        .split_once("\r\n\r\n")
        .map_or_else(String::new, |(_, body)| body.to_owned());
    (status, body)
}

#[tokio::test]
async fn the_reader_token_reads_the_live_hole_and_nothing_else() {
    let address = serve().await;
    let bearer = format!("Bearer {TOKEN}");
    let bearer = Some(bearer.as_str());

    let (status, body) = send(address, "GET", "/accounts/7/live", bearer).await;
    assert_eq!(status, 200);
    assert!(body.contains(r#"{"in_match":false}"#), "{body}");

    assert_eq!(
        send(address, "GET", "/accounts/7/live", Some("Bearer wrong"))
            .await
            .0,
        401
    );
    assert_eq!(send(address, "GET", "/accounts/7/live", None).await.0, 401);
    // The loadout is also readable; with no game service it says so rather than refusing.
    assert_eq!(
        send(address, "GET", "/accounts/7/loadout", bearer).await.0,
        409
    );

    // Every other route answers only a session cookie.
    for (method, path) in [
        ("GET", "/auth/me"),
        ("GET", "/accounts"),
        ("GET", "/accounts/7"),
        ("GET", "/accounts/7/ledger"),
        ("POST", "/accounts/7/balance"),
        ("POST", "/accounts/7/password"),
        ("GET", "/server/status"),
    ] {
        assert_eq!(
            send(address, method, path, bearer).await.0,
            401,
            "{method} {path}"
        );
    }
    // The readable paths take no other method.
    assert_eq!(
        send(address, "POST", "/accounts/7/live", bearer).await.0,
        405
    );
}
