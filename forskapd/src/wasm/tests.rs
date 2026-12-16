use super::*;
use anyhow::{Context, Result};
use forskap_api::admin::PluginErrorCode as Code;
use std::error::Error as _;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use wasm_encoder::Encode;

async fn serve(listener: &TcpListener, reply: &str) -> Result<Vec<String>> {
    let (mut socket, _) = listener.accept().await?;
    let mut reader = BufReader::new(&mut socket).lines();
    let mut cookies = Vec::new();
    while let Some(header) = reader.next_line().await? {
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("cookie")
        {
            cookies.push(value.trim().to_owned());
        }
    }
    socket.write_all(reply.as_bytes()).await?;
    Ok(cookies)
}

#[tokio::test]
async fn http_returns_redirects_and_checks_each_origin() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let mut transport = Http::new(&origin)?;
    let server = serve(
        &listener,
        "HTTP/1.1 302 Found\r\nLocation: https://other.invalid/\r\n\
         Set-Cookie: a=1\r\nSet-Cookie: b=2\r\nContent-Length: 4\r\n\r\nnext",
    );
    let request = |url: String| Request {
        method: "GET".to_owned(),
        url,
        headers: Headers::new(),
        body: String::new(),
    };
    let (reply, served) = tokio::join!(transport.exchange(request(origin)), server);
    served?;
    let reply = reply?;
    assert_eq!(reply.status, 302);
    assert_eq!(STANDARD.decode(reply.body)?, b"next");
    assert_eq!(reply.headers["set-cookie"], ["a=1", "b=2"]);
    let redirected = request(reply.headers["location"][0].clone());
    let error = transport
        .exchange(redirected)
        .await
        .err()
        .context("unexpected redirect access")?;
    assert_eq!(
        error.to_string(),
        "provider requested an unauthorized origin"
    );
    Ok(())
}

#[tokio::test]
async fn scoped_cookies_are_private_to_the_account() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let account = Arc::new(Jar::default());
    let origins = ["https://other.invalid".to_owned(), origin.clone()];
    let exchange = async |jar: Arc<Jar>, set_cookie: &str| {
        let mut http = Http::scoped(&origins, jar)?;
        let request = Request {
            method: "GET".into(),
            url: origin.clone(),
            headers: Headers::from([("CoOkIe".into(), vec!["guest=1".into()])]),
            body: String::new(),
        };
        let response =
            format!("HTTP/1.1 200 OK\r\nSet-Cookie: {set_cookie}\r\nContent-Length: 0\r\n\r\n");
        let server = serve(&listener, &response);
        let (reply, cookies) = tokio::join!(http.exchange(request), server);
        let reply = reply?;
        assert!(!reply.headers.contains_key("set-cookie"));
        cookies
    };
    assert!(
        exchange(account.clone(), "sid=abc; HttpOnly")
            .await?
            .is_empty()
    );
    assert!(exchange(Arc::default(), "sid=other").await?.is_empty());
    assert_eq!(
        exchange(account.clone(), "sid=; Max-Age=0").await?,
        ["sid=abc"]
    );
    assert!(exchange(account, "sid=fresh").await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn scoped_http_denies_ungranted_origins_and_userinfo() -> Result<()> {
    let error = Http::scoped(&["invalid".into()], Arc::default())
        .err()
        .context("accepted malformed origin")?;
    assert_eq!(error.code(), Code::invalid_manifest);
    assert!(error.source().is_some());
    for origin in [
        "file:///",
        "https://user@example.com",
        "https://example.com/path",
    ] {
        assert!(matches!(
            Http::scoped(&[origin.into()], Arc::default()),
            Err(Error::InvalidOrigin)
        ));
    }
    for (origins, url) in [
        (vec![], "https://one.invalid"),
        (
            vec!["https://one.invalid".into()],
            "https://one.invalid:1234",
        ),
        (
            vec!["https://one.invalid".into()],
            "https://user@one.invalid",
        ),
        (vec!["https://one.invalid".into()], "http://one.invalid"),
    ] {
        let mut http = Http::scoped(&origins, Arc::default())?;
        let error = http
            .exchange(Request {
                method: "GET".into(),
                url: url.into(),
                headers: Headers::new(),
                body: String::new(),
            })
            .await
            .err()
            .context("unexpected access")?;
        assert_eq!(error.code(), Code::permission_denied);
        assert_eq!(
            error.to_string(),
            "provider requested an unauthorized origin"
        );
    }
    Ok(())
}

// Tiny WASI command with two iovecs. No external compiler needed for the fixture.
fn guest(data: &[u8], output_len: usize, before_write: &[u8]) -> Vec<u8> {
    let mut bytes = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id, payload: &[u8]| {
        bytes.push(id);
        payload.len().encode(&mut bytes);
        bytes.extend_from_slice(payload);
    };
    section(1, b"\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7f\x60\0\0");
    section(
        2,
        b"\x03\x16wasi_snapshot_preview1\x08fd_write\0\0\
        \x16wasi_snapshot_preview1\x07fd_read\0\0\
        \x0aforskap_v1\x0dhttp_exchange\0\0",
    );
    section(3, &[1, 1]);
    section(5, &[1, 0, 0x81, 1]); // 129 pages for the overflow case
    section(7, b"\x02\x06memory\x02\0\x06_start\0\x03");

    let mut body = vec![0]; // no locals
    body.extend_from_slice(before_write);
    // fd_write(1, 0, 1, 16), then corrupt the first output byte to detect reused memory.
    body.extend_from_slice(
        b"\x41\x01\x41\0\x41\x01\x41\x10\x10\0\x1a\
        \x41\x20\x41\0\x3a\0\0\x0b",
    );
    let mut code = vec![1];
    body.len().encode(&mut code);
    code.extend(body);
    section(10, &code);

    let mut init = vec![1, 0, 0x41, 0, 0x0b];
    (32 + data.len()).encode(&mut init);
    for word in [32, output_len as u32, 42, 512, 0, 0, 0, 0] {
        init.extend(word.to_le_bytes());
    }
    init.extend_from_slice(data);
    section(11, &init);
    bytes
}

fn reply(data: &str) -> Vec<u8> {
    guest(data.as_bytes(), data.len(), &[])
}

#[tokio::test]
async fn v0_envelope_fresh_memory_and_shared_compilation() -> Result<()> {
    // fd_read(0, 8, 1, 16) reads the invocation between {"result": and }.
    let output = format!(r#"{{"result":{}}}"#, " ".repeat(512));
    let bytes = guest(
        output.as_bytes(),
        output.len(),
        b"\x41\0\x41\x08\x41\x01\x41\x10\x10\x01\x1a",
    );
    let plugin = Plugin::from_bytes(bytes.clone());
    let other = Plugin::from_bytes(bytes);
    assert!(plugin.module.get().is_none());
    assert!(Arc::ptr_eq(&plugin.module, &other.module));
    for operation in ["query", "fetch", "authenticate", "prepare", "execute"] {
        let input = serde_json::json!({"n":u64::MAX});
        let got = plugin
            .call(operation, "sample", input.clone(), None)
            .await?;
        assert_eq!(
            got,
            serde_json::json!({
                "protocol":"v0", "operation":operation, "handler":"sample", "input":input
            })
        );
    }
    assert!(other.module.get().is_some());
    Ok(())
}

#[tokio::test]
async fn module_errors_are_distinct_from_guest_traps() {
    let input = serde_json::json!({});
    let error = Plugin::from_bytes(vec![])
        .call("query", "", input.clone(), None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::invalid_artifact);
    assert!(matches!(error, Error::Compile(_)));
    assert!(error.source().is_some());

    // The guest traps on an unreachable instruction before writing its result.
    let error = Plugin::from_bytes(guest(b"", 0, &[0]))
        .call("query", "", input, None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::execution_failed);
    let Error::Execution(source) = error else {
        panic!("{error}")
    };
    assert!(matches!(
        source.downcast_ref::<wasmtime::Trap>(),
        Some(wasmtime::Trap::UnreachableCodeReached)
    ));
    let exhausted = Error::execution(wasmtime::Trap::OutOfFuel.into());
    assert_eq!(exhausted.code(), Code::limit_exceeded);
}

#[tokio::test]
async fn invalid_invocations_and_replies_are_rejected() {
    let input = serde_json::json!({});
    for data in [
        "",
        "broken",
        "{}",
        r#"{"result":null}"#,
        r#"{"result":{}}{}"#,
        r#"{"result":{},"error":"bad"}"#,
        r#"{"error":1}"#,
        r#"{"error":""}"#,
    ] {
        let error = Plugin::from_bytes(reply(data))
            .call("query", "", input.clone(), None)
            .await
            .unwrap_err();
        assert_eq!(error.code(), Code::invalid_output, "{data}");
        if data == "broken" {
            assert!(error.source().unwrap().is::<serde_json::Error>());
        }
    }
    let plugin = Plugin::from_bytes(reply(r#"{"error":"failure"}"#));
    assert!(matches!(
        plugin.call("private", "", input.clone(), None).await,
        Err(Error::UnsupportedOperation)
    ));
    let error = plugin
        .call("query", "", Value::Null, None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::internal);
    assert!(matches!(error, Error::InvalidInput));
    assert!(plugin.module.get().is_none());
    let error = plugin.call("query", "", input, None).await.unwrap_err();
    assert_eq!(error.code(), Code::execution_failed);
    assert_eq!(error.to_string(), "plugin handler failed");
}

#[tokio::test]
async fn invocation_limits_report_the_failed_bound() {
    let data = serde_json::json!({"error":"x".repeat(MAX_ERROR+1)});
    let plugin = Plugin::from_bytes(reply(&data.to_string()));
    let large_input = serde_json::json!({"arg":"x".repeat(MAX_MESSAGE)});
    let error = plugin
        .call("query", "", large_input, None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::limit_exceeded);
    assert_eq!(error.to_string(), "plugin input: message exceeds 8 MiB");
    assert!(plugin.module.get().is_none());
    let error = plugin
        .call("query", "", serde_json::json!({}), None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::limit_exceeded);
    assert_eq!(error.to_string(), "plugin error exceeds 4 KiB");
    let plugin = Plugin::from_bytes(guest(b"", MAX_MESSAGE + 2, &[]));
    let error = plugin
        .call("query", "", serde_json::json!({}), None)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::limit_exceeded);
    assert_eq!(error.to_string(), "plugin output exceeds 8 MiB");
}

fn network_guest() -> Vec<u8> {
    let reply = r#"{"result":{}}"#;
    let request = r#"{"method":"GET","url":"https://one.invalid/","body":""}"#;
    // http_exchange(32 + reply.len(), request.len(), 1024, 1024)
    let mut call = vec![0x41, (32 + reply.len()) as u8, 0x41, request.len() as u8];
    call.extend_from_slice(b"\x41\x80\x08\x41\x80\x08\x10\x02\x1a");
    guest(format!("{reply}{request}").as_bytes(), reply.len(), &call)
}

#[derive(Default, Clone)]
struct Replay(Arc<Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl Transport for Replay {
    async fn exchange(&mut self, request: Request) -> super::Result<Response> {
        self.0.lock().unwrap().push(request.url);
        Ok(Response {
            status: 200,
            headers: Headers::new(),
            body: String::new(),
        })
    }
}

#[tokio::test]
async fn http_is_available_only_to_granted_operations() -> Result<()> {
    let replay = Replay::default();
    let plugin = Plugin::from_bytes(network_guest());
    for operation in [
        "describe",
        "query",
        "fetch",
        "authenticate",
        "prepare",
        "execute",
    ] {
        let result = plugin
            .call_with_transport(
                operation,
                "",
                serde_json::json!({}),
                Some(Box::new(replay.clone())),
            )
            .await;
        match operation {
            "describe" | "query" | "prepare" => {
                let error = result.unwrap_err();
                assert!(matches!(error, Error::HttpAccessDenied));
                assert_eq!(error.code(), Code::permission_denied);
                assert_eq!(error.to_string(), "plugin HTTP access denied");
            }
            _ => assert_eq!(result?, serde_json::json!({})),
        }
    }
    assert!(matches!(
        plugin.call("fetch", "", serde_json::json!({}), None).await,
        Err(Error::HttpAccessDenied)
    ));
    assert_eq!(*replay.0.lock().unwrap(), ["https://one.invalid/"; 3]);

    Ok(())
}

#[tokio::test]
async fn guest_message_cannot_report_a_host_denial() {
    let error = Plugin::from_bytes(reply(r#"{"error":"plugin HTTP access denied"}"#))
        .call("query", "", serde_json::json!({}), None)
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Provider));
    assert_eq!(error.code(), Code::execution_failed);
}

#[tokio::test(start_paused = true)]
async fn timeout_includes_pending_imports() {
    struct Pending;
    #[async_trait::async_trait]
    impl Transport for Pending {
        async fn exchange(&mut self, _: Request) -> super::Result<Response> {
            std::future::pending().await
        }
    }
    let error = Plugin::from_bytes(network_guest())
        .call_with_transport("fetch", "", serde_json::json!({}), Some(Box::new(Pending)))
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::timed_out);
    assert!(matches!(error, Error::TimedOut(_)));
    assert_eq!(error.to_string(), "provider timed out");
}

#[tokio::test]
async fn guest_error_content_is_discarded_before_caching_or_logging() {
    let plugin = Plugin::from_bytes(reply(r#"{"error":"private-token-123"}"#));
    let err = plugin
        .call(
            "fetch",
            "sync",
            serde_json::json!({"credentials":{"token":"private-token-123"}}),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "plugin handler failed");
    assert!(!format!("{err:?}").contains("private-token-123"));
}
