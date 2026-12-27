//! `test_browser_pause.py`, `test_browser_picker.py` and the page side of `test_browser_hittest.py`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use futures::{SinkExt, StreamExt};
use nx_browser::cdp::{Cdp, CdpClient, CdpError};
use nx_browser::page::{AnimationPause, HitTest, PAUSE_SOURCE, PageError, Picker};
use nx_browser::tools::BrowserError;
use serde_json::{Value, json};

use crate::support::*;

/// A page whose pause shim and isolated world behave like the real ones.
struct Page {
    cdp: Arc<FakeCdp>,
    paused: Arc<AtomicBool>,
    stale: Arc<AtomicBool>,
    refuse_rate: Arc<AtomicBool>,
}

fn page() -> Page {
    let (paused, stale, refuse_rate) = <(Arc<AtomicBool>, Arc<AtomicBool>, Arc<AtomicBool>)>::default();
    let (held, old, refuse) = (paused.clone(), stale.clone(), refuse_rate.clone());
    let cdp = FakeCdp::new(move |method, params| {
        let expression = params["expression"].as_str().unwrap_or_default();
        let value = |value: Value| Ok(json!({"result": {"value": value}}));
        match method {
            "Target.attachToTarget" => Ok(json!({"sessionId": "S1"})),
            "Page.getFrameTree" => Ok(json!({"frameTree": {"frame": {"id": "F"}}})),
            "Page.createIsolatedWorld" => Ok(json!({"executionContextId": 7})),
            "Animation.setPlaybackRate" if refuse.load(Ordering::Relaxed) => {
                Err(CdpError::Failed("Animation domain unavailable".into()))
            }
            "Runtime.evaluate" if expression.starts_with("globalThis.__nexusHitTest") => {
                if old.swap(false, Ordering::Relaxed) {
                    return Err(CdpError::Failed("stale context".into()));
                }
                value(json!({"hit": true}))
            }
            "Runtime.evaluate" if expression.ends_with("getAnimations().length") => value(json!(3)),
            "Runtime.evaluate" if expression.ends_with("(\"pause\")") => {
                held.store(true, Ordering::Relaxed);
                value(json!({"paused": true, "media": 2, "svg": 1, "images": 1, "timers": 0, "frames": 0}))
            }
            "Runtime.evaluate" if expression.ends_with("(\"resume\")") => {
                held.store(false, Ordering::Relaxed);
                value(json!({"paused": false, "media": 0, "svg": 0, "images": 0, "timers": 4, "frames": 0}))
            }
            "Runtime.evaluate" if expression.ends_with("(\"state\")") => {
                value(json!({"paused": held.load(Ordering::Relaxed)}))
            }
            _ => Ok(json!({})),
        }
    });
    Page { cdp, paused, stale, refuse_rate }
}

impl Page {
    fn pause(&self) -> Arc<AnimationPause> {
        AnimationPause::new(self.cdp.clone(), Arc::new(HitTest::new(self.cdp.clone())))
    }

    fn navigate(&self, frame: Value) {
        let event = json!({"method": "Page.frameNavigated", "sessionId": "S1", "params": {"frame": frame}});
        self.cdp.listeners.emit(&event);
    }

    /// Waits for the release that a navigation spawns.
    async fn released(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.cdp.methods().last().map(String::as_str) != Some("Animation.disable") {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

async fn state(pause: &AnimationPause, action: &str) -> Value {
    pause.command("T1", action).await.unwrap()
}

#[tokio::test]
async fn pause_freezes_by_playback_rate_and_the_page_shim_and_resume_restores() {
    let page = page();
    let pause = page.pause();
    assert_eq!(state(&pause, "state").await["paused"], false);
    assert!(!page.cdp.methods().contains(&"Animation.enable".to_owned()), "an unpaused page is left alone");
    assert_eq!(
        state(&pause, "pause").await,
        json!({"paused": true, "animations": 3, "media": 2, "svg": 1, "images": 1, "timers": 0, "frames": 0})
    );
    assert_eq!(page.cdp.sent("Animation.setPlaybackRate"), [json!({"playbackRate": 0})]);
    let methods = page.cdp.methods();
    let at = |name: &str| methods.iter().position(|m| m == name).unwrap();
    assert!(at("Animation.enable") < at("Animation.setPlaybackRate"));
    let shim: Vec<Value> = page
        .cdp
        .sent("Runtime.evaluate")
        .into_iter()
        .filter(|p| p["expression"].as_str().unwrap().contains(PAUSE_SOURCE))
        .collect();
    assert!(!shim.is_empty() && shim[0].get("contextId").is_none(), "the page's main world");
    assert_eq!(state(&pause, "state").await["paused"], true);

    let resumed = state(&pause, "resume").await;
    assert_eq!((&resumed["paused"], &resumed["timers"], &resumed["media"]), (&json!(false), &json!(4), &json!(2)));
    assert!(page.cdp.sent("Animation.setPlaybackRate").contains(&json!({"playbackRate": 1})));
    assert_eq!(page.cdp.methods().last().unwrap(), "Animation.disable");
    assert_eq!(state(&pause, "state").await["paused"], false);
    assert_eq!(state(&pause, "resume").await["paused"], false);
    assert!(matches!(pause.command("T1", "freeze").await, Err(PageError::Value(_))));
}

#[tokio::test]
async fn a_main_frame_navigation_or_a_new_document_ends_the_pause() {
    let page = page();
    let pause = page.pause();
    state(&pause, "pause").await;
    page.navigate(json!({"id": "sub", "parentId": "F"}));
    assert_eq!(state(&pause, "state").await["paused"], true, "an iframe keeps the pause");
    page.navigate(json!({"id": "F"}));
    page.released().await;
    assert_eq!(page.cdp.sent("Animation.setPlaybackRate").last(), Some(&json!({"playbackRate": 1})));
    assert_eq!(state(&pause, "state").await["paused"], false);

    state(&pause, "pause").await;
    page.paused.store(false, Ordering::Relaxed); // a new document whose navigation event was missed
    assert_eq!(state(&pause, "state").await["paused"], false);
    assert_eq!(page.cdp.methods().last().unwrap(), "Animation.disable");
}

#[tokio::test]
async fn a_failed_pause_is_an_error_not_a_fake_pause() {
    let page = page();
    let pause = page.pause();
    page.refuse_rate.store(true, Ordering::Relaxed);
    assert!(matches!(pause.command("T1", "pause").await, Err(PageError::Cdp(_))));
    assert_eq!(state(&pause, "state").await["paused"], false);
}

#[tokio::test]
async fn hit_testing_retries_once_in_a_stale_world() {
    let page = page();
    let hit = HitTest::new(page.cdp.clone());
    page.stale.store(true, Ordering::Relaxed);
    let result = hit.command("T1", &json!({"action": "point", "x": 1})).await.unwrap();
    assert!(result["hit"] == true && result["roundtrip_ms"].is_number());
    assert_eq!(page.cdp.sent("Page.createIsolatedWorld").len(), 2);
}

#[tokio::test]
async fn a_picker_and_hit_tester_belong_to_owned_tabs_of_the_running_browser() {
    let env = env();
    env.launching();
    let tab = env.open("s", "https://shop.example/cart").await;
    let point = json!({"action": "point", "x": 1});
    assert!(matches!(env.service.picker_for(&tab), Err(BrowserError::TabNotFound(_))), "no picker attached");
    assert!(matches!(env.service.hit_test("missing", &point).await, Err(BrowserError::TabNotFound(_))));
    env.window().answers(|method, _| {
        Ok(match method {
            "Target.attachToTarget" => json!({"sessionId": "S1"}),
            "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "F"}}}),
            "Page.createIsolatedWorld" => json!({"executionContextId": 7}),
            "Runtime.evaluate" => json!({"result": {"value": {"paused": false}}}),
            _ => json!({}),
        })
    });
    assert!(env.service.hit_test(&tab, &point).await.unwrap().is_ok());
    let animations = json!({"action": "animations"});
    assert_eq!(env.service.hit_test(&tab, &animations).await.unwrap().unwrap()["paused"], false);
}

#[tokio::test]
async fn a_comment_from_the_viewer_uses_the_pages_title_and_a_cropped_screenshot() {
    let env = env();
    env.launching();
    let tab = env.open("s", "https://shop.example/cart").await;
    let launched = locked(&env.machine.launched)[0].0.clone();
    let picker = Picker::new(env.window());
    assert!(launched.picker.set(picker).is_ok());
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(200, 100).write_to(&mut png, image::ImageFormat::Png).unwrap();
    let png = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    let capture = Arc::new(AtomicBool::new(false));
    let works = capture.clone();
    let shot = png.clone();
    let page = tab.clone();
    env.window().answers(move |method, _| {
        Ok(match method {
            "Target.getTargets" => json!({"targetInfos": [{"targetId": page, "type": "page",
                "title": "Title of https://shop.example/cart", "url": "https://shop.example/cart"}]}),
            "Target.attachToTarget" => json!({"sessionId": "S1"}),
            "Runtime.evaluate" => json!({"result": {"value": {"width": 200, "height": 100}}}),
            "Page.captureScreenshot" if works.load(Ordering::Relaxed) => json!({"data": shot}),
            _ => json!({}),
        })
    });
    let pins = json!([{"region": true, "x": 30, "y": 30, "w": 40, "h": 20, "comment": "Typo here"}]);
    let lost = env.service.comment_body(&tab, pins.clone()).await.unwrap();
    assert!(lost.get("image").is_none(), "a capture failure keeps the comment");
    assert_eq!(lost["pins"], pins);
    assert_eq!(
        (&lost["title"], &lost["url"]),
        (&json!("Title of https://shop.example/cart"), &json!("https://shop.example/cart"))
    );

    capture.store(true, Ordering::Relaxed);
    let attached = json!({"method": "Target.attachedToTarget",
                          "params": {"targetInfo": {"type": "page", "targetId": tab}}});
    env.window().listeners.emit(&attached);
    let body = env.service.comment_body(&tab, pins).await.unwrap();
    assert_eq!(body["image"]["mime"], "image/jpeg");
    let data = base64::engine::general_purpose::STANDARD.decode(body["image"]["data"].as_str().unwrap()).unwrap();
    let cropped = image::load_from_memory(&data).unwrap();
    assert_eq!((cropped.width(), cropped.height()), (88, 68), "the pin with its margin");
    let bad = env.service.comment_body(&tab, json!([])).await.unwrap_err();
    assert!(matches!(bad, BrowserError::Invalid(_)), "{bad}");
}

#[tokio::test]
async fn the_engines_gateway_marker_never_becomes_tab_metadata() {
    let env = env();
    env.launching();
    locked(&env.machine.window).engine = true;
    let marker = "data:text/html,nexus-gateway-secret-123";
    let tab = env.open("s", marker).await;
    let shown = |tabs: Vec<Value>| (tabs[0]["title"].clone(), tabs[0]["url"].clone());
    assert_eq!(shown(env.service.tabs().await), (json!(""), json!("about:blank")));
    env.go("s", &format!("navigate('{tab}', 'https://example.com/')")).await;
    let real = (json!("Title of https://example.com/"), json!("https://example.com/"));
    assert_eq!(shown(env.service.tabs().await), real);
    env.go("s", &format!("navigate('{tab}', '{marker}')")).await;
    assert_eq!(shown(env.service.tabs().await), real);
}

#[tokio::test]
async fn overlapping_cdp_commands_keep_their_own_replies_and_new_pages_are_focused() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let mut waiting = Vec::new();
        while let Some(Ok(message)) = ws.next().await {
            let Ok(request) = serde_json::from_str::<Value>(message.to_text().unwrap_or_default()) else { break };
            let method = request["method"].as_str().unwrap().to_owned();
            locked(&log).push(method.clone());
            let id = request["id"].clone();
            let mut replies = Vec::new();
            match method.as_str() {
                // Answered in the reverse of the order asked.
                "first" | "second" => {
                    waiting.push((id, method));
                    if waiting.len() == 2 {
                        replies.extend(waiting.drain(..).rev().map(|(id, m)| json!({"id": id, "result": {"m": m}})));
                    }
                }
                "Bad" => replies.push(json!({"id": id, "error": {"code": 1, "message": "no"}})),
                "Good" => {
                    replies.push(json!({"id": id, "result": {}}));
                    replies.push(json!({"method": "Target.attachedToTarget",
                                        "params": {"sessionId": "S", "targetInfo": {"type": "page"}}}));
                }
                "Emulation.setFocusEmulationEnabled" => break,
                _ => {}
            }
            for reply in replies {
                ws.send(reply.to_string().into()).await.unwrap();
            }
        }
    });
    let cdp = CdpClient::connect(&url, Duration::from_secs(5)).await.unwrap();
    let five = Duration::from_secs(5);
    let (first, second) =
        tokio::join!(cdp.send_to("first", json!({}), None, five), cdp.send_to("second", json!({}), None, five));
    assert_eq!((first.unwrap()["m"].clone(), second.unwrap()["m"].clone()), (json!("first"), json!("second")));
    let bad = cdp.send_to("Bad", json!({}), None, five).await.unwrap_err();
    assert_eq!(bad.to_string(), "CDP: {'code': 1, 'message': 'no'}");
    cdp.send_to("Good", json!({}), None, five).await.unwrap();
    tokio::time::timeout(five, async {
        while locked(&seen).last().map(String::as_str) != Some("Emulation.setFocusEmulationEnabled") {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(matches!(cdp.send_to("Later", json!({}), None, five).await, Err(CdpError::Failed(_))));
}
