//! Offline fixtures exercise the same binding, cursor, encrypted store, hub port and records
//! the live channel uses. No provider credential or network service is needed.
use super::*;
use crate::channels::Channel;
use nypi_ai::providers::faux::{FauxProvider, FauxResponse};

fn bound(paths: &Paths) -> State {
    let store = SecretStore::open(&paths.home).unwrap();
    State::bind(
        paths,
        &store,
        Confirmation::read(&json!({"ilink_user_id":"owner","ilink_bot_id":"bot","bot_token":"test-bot-credential","baseurl":api::ORIGIN})).unwrap(),
    )
    .unwrap()
}

/// A command queued in a hub that dies before it reads anything must be deliverable after restart.
#[tokio::test]
async fn a_wechat_input_queued_at_shutdown_stays_deliverable_after_restart() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    bound(&paths);
    let retry = Settings::default().retry;
    let batch = json!({"get_updates_buf":"page-1","msgs":[{"from_user_id":"owner","to_user_id":"bot","message_type":1,
        "message_id":42,"context_token":"test-context","create_time_ms":Utc::now().timestamp_millis(),
        "item_list":[{"type":1,"text_item":{"text":"Check the draft"}}]}]});
    let faux = FauxProvider::new(vec![FauxResponse::text("Received the draft.")]);
    let hub = crate::daemon::tests::primary(crate::daemon::tests::runtime(home.path(), work.path(), &faux));
    let (port, sender, mut queue) = crate::daemon::tests::paused_input(hub.thread().port());
    let before = Wechat::open(&paths, &retry).unwrap();
    let offered = batch.clone();
    let handling = tokio::spawn(async move { before.batch(&port, &mut ExchangeTracker::new(), offered).await });
    // Observe submission without running it. Closing this process leaves only the files on disk.
    let command = tokio::time::timeout(Duration::from_secs(4), queue.recv()).await.unwrap().unwrap();
    assert!(matches!(command.request.command, nypi_hub_proto::Command::Prompt(_)));
    drop(command);
    drop(queue);
    drop(sender);
    // The failed receipt leaves both persistent acknowledgements for redelivery.
    assert!(tokio::time::timeout(Duration::from_secs(4), handling).await.unwrap().unwrap().is_err());
    let saved = State::load(&paths).unwrap().unwrap();
    assert!(saved.processed.is_empty());
    assert!(saved.cursor.is_empty());
    drop(hub);
    assert!(faux.requests().is_empty());
    let again = Wechat::open(&paths, &retry).unwrap();
    let hub = crate::daemon::tests::primary(crate::daemon::tests::runtime(home.path(), work.path(), &faux));
    let port = hub.thread().port();
    let mut records = port.records();
    let mut tracker = ExchangeTracker::new();
    again.batch(&port, &mut tracker, batch).await.unwrap();
    tokio::time::timeout(Duration::from_secs(4), async {
        while let Ok(out) = records.recv().await {
            if !tracker.observe(&out.record).of.is_empty()
                && lines(&out.record).contains(&"Received the draft.".to_string())
            {
                return;
            }
        }
        panic!("the hub left before accepting the redelivered message");
    })
    .await
    .expect("the persisted cursor discarded a message that no hub had taken");
    assert_eq!(faux.requests().len(), 1);
}

#[tokio::test]
async fn only_the_bound_user_advances_the_window_and_the_hub_replies_in_the_same_exchange() {
    let home = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let initial = bound(&paths);
    let settings = Settings::default();
    let channel = Wechat::open(&paths, &settings.retry).unwrap();
    assert!(!channel.deliver_notice("before the first inbound").await);
    let faux = FauxProvider::new(vec![FauxResponse::text("收到了")]);
    let hub = crate::daemon::tests::primary(crate::daemon::tests::runtime(home.path(), work.path(), &faux));
    let port = hub.thread().port();
    let mut records = port.records();
    let mut tracker = ExchangeTracker::new();
    let t = Utc::now().timestamp_millis();
    let incoming = |sender: &str, id, token: &str| {
        json!({"from_user_id":sender,"to_user_id":"bot","message_type":1,
        "message_id":id,"context_token":token,"create_time_ms":t,
        "item_list":[{"type":1,"text_item":{"text":"hello test-bot-credential"}}]})
    };
    let good = incoming("owner", 1, "test-reply-context");
    let mut group = good.clone();
    group["group_id"] = json!("group");
    let mut echo = good.clone();
    echo["message_type"] = json!(2);
    channel.batch(&port,&mut tracker,json!({"get_updates_buf":"next-page","msgs":[group,echo,incoming("other",2,"foreign-context"),good.clone(),good]})).await.unwrap();
    // A full final reply comes through the regular hub with one accepted input.
    let words = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let out = records.recv().await.unwrap();
            if !tracker.observe(&out.record).of.is_empty() {
                let words = lines(&out.record);
                if !words.is_empty() {
                    break words;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(words, ["收到了"]);
    assert_eq!(faux.requests().len(), 1);
    let serialized = serde_json::to_string(&faux.requests()[0].messages).unwrap();
    assert!(!serialized.contains("test-bot-credential"));
    drop(channel);
    let reopened = Wechat::open(&paths, &settings.retry).unwrap();
    {
        let mut s = reopened.state.lock().await;
        assert_eq!(s.cursor, "next-page");
        assert_eq!(s.processed.len(), 1);
        assert!(s.fresh(Utc::now()));
        let context = reopened.store.get(&initial.handle("context")).unwrap().unwrap();
        assert_eq!(context.expose(), "test-reply-context");
        assert!(!format!("{context:?}").contains(context.expose()));
        let on_disk = std::fs::read_to_string(paths.home.join("wechat/account.json")).unwrap();
        for secret in [context.expose(), "test-bot-credential"] {
            assert!(!on_disk.contains(secret));
        }
        s.inbound = Some(Utc::now() - chrono::Duration::hours(24));
    }
    // A stale window reaches the next configured outlet and the outbox records its receipt.
    let outlets = crate::notify::Outlets::default();
    outlets.set(super::super::Channels::of(vec![Arc::new(reopened)]));
    let mut settings = settings;
    settings.notify.channels = vec![nypi_core::config::NotifyChannel::Command {
        command: vec!["tee".into(), work.path().join("received").display().to_string()],
        stdin: Some("{text}".into()),
    }];
    let notifier = crate::notify::Notifier::build(&settings, &paths, work.path(), false).with_outlets(&outlets);
    let notice = crate::notify::Notice {
        source: "test",
        level: nypi_core::inspector::AlertLevel::Notice,
        text: "offline fallback receipt",
        task: None,
        shown_in: None,
    };
    assert!(crate::notify::post(&paths, Some(&notifier), notice).await.is_empty());
    let entries = nypi_core::outbox::Outbox::new(paths.outbox()).load();
    assert_eq!(entries[0].delivered, ["command tee"]);
    assert_eq!(std::fs::read_to_string(work.path().join("received")).unwrap(), "offline fallback receipt");
}

#[test]
fn a_binding_and_a_send_require_unambiguous_provider_facts() {
    assert!(api::origin("https://ilinkai.weixin.qq.com/").is_ok());
    assert!(api::origin("https://ilinkai.weixin.qq.com.example.com").is_err());
    assert!(api::origin("https://user@ilinkai.weixin.qq.com").is_err());
    assert!(api::accepted(&json!({"ret":0})));
    assert!(api::accepted(&json!({})));
    for bad in [json!(null), json!({"ret":-2}), json!({"ret":0,"errcode":-14})] {
        assert!(!api::accepted(&bad));
    }
    for page in [json!({"ret":0}), json!({"msgs":[]}), json!({"get_updates_buf":"next"})] {
        assert!(api::valid_updates(&page));
    }
    for bad in [json!({}), json!({"msgs":{},"ret":0}), json!({"ret":0,"errcode":-14})] {
        assert!(!api::valid_updates(&bad));
    }
    // Build the real HTTP request offline. The secret transport is a bearer header and a JSON field.
    let sent = api::call(
        &api::client().unwrap(),
        api::ORIGIN,
        "bot-fixture",
        "sendmessage",
        api::message("owner", "window-fixture", "hello"),
    )
    .build()
    .unwrap();
    assert_eq!(sent.url().as_str(), format!("{}/ilink/bot/sendmessage", api::ORIGIN));
    assert_eq!(sent.headers()["authorization"], "Bearer bot-fixture");
    let body: Value = serde_json::from_slice(sent.body().unwrap().as_bytes().unwrap()).unwrap();
    assert_eq!(body["msg"]["to_user_id"], "owner");
    assert_eq!(body["msg"]["context_token"], "window-fixture");
    assert_eq!(body["msg"]["item_list"][0]["text_item"]["text"], "hello");
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    assert!(Confirmation::read(&json!({"bot_token":"unbound","ilink_bot_id":"bot"})).is_err());
    assert!(State::load(&paths).unwrap().is_none());
}

/// A loopback provider sees the QR challenge ID only on its poll. The confirming response
/// supplies the owner and token to the hub; the scannable content carries neither.
#[tokio::test]
async fn the_qr_and_its_confirmation_use_one_provider_flow() {
    use hyper::{
        Request, Response,
        body::{Bytes, Incoming},
        service::service_fn,
    };
    use std::convert::Infallible;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let provider = tokio::spawn(async move {
        // Force a fresh connection for each request so the fixture can join both HTTP tasks.
        for path in ["/ilink/bot/get_bot_qrcode", "/ilink/bot/get_qrcode_status"] {
            let (stream, _) = listener.accept().await.unwrap();
            let service = service_fn(move |request: Request<Incoming>| async move {
                assert_eq!(request.uri().path(), path);
                let answer = if path.ends_with("get_bot_qrcode") {
                    assert_eq!(request.method(), hyper::Method::POST);
                    assert_eq!(request.uri().query(), Some("bot_type=3"));
                    json!({"qrcode":"poll-ticket","qrcode_img_content":"scan-this"})
                } else {
                    assert_eq!(request.method(), hyper::Method::GET);
                    assert_eq!(request.uri().query(), Some("qrcode=poll-ticket"));
                    json!({"status":"confirmed","ilink_user_id":"self","ilink_bot_id":"bot","bot_token":"sealed-fixture"})
                };
                Ok::<_, Infallible>(
                    Response::builder()
                        .header("connection", "close")
                        .body(http_body_util::Full::new(Bytes::from(answer.to_string())))
                        .unwrap(),
                )
            });
            hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .await
                .unwrap();
        }
    });
    let qr = Qr::at(reqwest::Client::builder().no_proxy().build().unwrap(), &base).await.unwrap();
    assert_eq!(qr.content, "scan-this");
    let account = qr.confirm().await.unwrap();
    assert_eq!(account.owner, "self");
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    save_binding(&paths, account).unwrap();
    let state = State::load(&paths).unwrap().unwrap();
    let store = SecretStore::open(&paths.home).unwrap();
    assert_eq!(store.get(&state.handle("bot")).unwrap().unwrap().expose(), "sealed-fixture");
    provider.await.unwrap();
}

/// The supervisor obtains the primary receipt over the local owner socket before using a fallback.
#[tokio::test]
async fn standalone_notices_use_the_hubs_wechat_receipt() {
    use tokio::io::{AsyncWriteExt, BufReader};
    let home = tempfile::tempdir().unwrap();
    let paths = Paths { home: home.path().into() };
    let listener = nypi_mesh::owner_socket::bind(&paths.hub_socket(), "test").unwrap();
    let hub = tokio::spawn(async move {
        for accepted in [true, false] {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut lines = nypi_node::lines::Lines::new(BufReader::new(read), 4096);
            let line = lines.next_line().await.unwrap().unwrap();
            let command = nypi_hub_proto::Request::read(&line).unwrap().command;
            assert!(matches!(command,nypi_hub_proto::Command::WechatNotice{text} if text=="wake"));
            let receipt: HubRecord = FromHub::WechatDelivery { accepted }.into();
            write.write_all(format!("{}\n", serde_json::to_string(&receipt).unwrap()).as_bytes()).await.unwrap();
        }
    });
    assert!(via_hub(&paths, "wake").await);
    assert!(!via_hub(&paths, "wake").await);
    hub.await.unwrap();
    assert!(!via_hub(&paths, "wake").await);
}
