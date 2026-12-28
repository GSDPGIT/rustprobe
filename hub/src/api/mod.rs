//! Modular HTTP & WebSocket API surface for the RustProbe Hub.

pub(crate) mod endpoint;
mod guard;
pub(crate) mod integrations;
mod live_ws;
mod nodes;
mod probes;
mod push;
pub(crate) mod reply;
mod settings;
mod status;
mod themes;
mod uploads;
mod views;

pub(crate) use guard::{
    accepts, answer, bad, changed, fail, fail as err, https_domain, json_answer, saved, site_origin, updated, INTERNAL,
};
pub use guard::{plain_errors, same_origin_writes, Admin, BodyResult};

pub use integrations::{
    badge_node, badge_summary, create_api_key, delete_api_key, exec_batch_ops, exec_node_ops,
    fleet_overview, list_api_keys, ops_identity, prometheus_metrics, widget_overview,
};
pub use endpoint::MAX_FRAME;
pub use live_ws::live_ws;
pub(crate) use nodes::{left_of, trim, validate_patch, REGISTER_LIMIT};
pub use nodes::{
    agent_register, batch_nodes_as, close_register, create_node, delete_node, node_token,
    open_register, patch_traffic, reorder_nodes, reset_token, unresolved_zones, update_node_as,
    update_nodes,
};
pub(crate) use probes::valid_probe_target;
pub use probes::{
    delete_ping_task, ping_tasks_view, reorder_ping_tasks, reprobe_node, save_ping_task,
    set_node_ping_tasks, update_ping_task,
};
pub use push::{
    delete_push_check, list_push_checks, public_push_checks, push_heartbeat,
    push_check_history, save_push_check,
};
pub use settings::{delete_session, save_settings, sessions, settings};
pub(crate) use status::validate_status_page;
pub use status::{
    admin_delete_incident, admin_delete_status_page, admin_delete_status_subscriber,
    admin_list_incidents, admin_list_status_pages, admin_list_status_subscribers,
    admin_save_incident, admin_save_status_page, public_incidents, public_status_page, status_page_by_host,
    status_page_rss, subscribe_status_page, subscribe_status_page_preflight,
};
pub use themes::{
    delete_theme, install_theme, save_theme_config, theme_config, theme_preview, themes,
    update_theme, upload_theme, versions,
};
pub use uploads::{db_backup, db_restore, db_stats, db_vacuum, MAX_CHUNK, MAX_RESTORE};
pub(crate) use views::{gzip_bytes, invalidate_snapshot, report_contract};
pub use views::{focus_probes, fx_rates, latency_matrix, me, metrics, nodes, Frame, RateBook, ViewCache};
pub(crate) use crate::{App, Shared};

scenarios! {
    shared {
        use std::net::SocketAddr;

        use axum::{body::{to_bytes, Body}, http::Method};
        use super::endpoint::*;
        use super::guard::{
            check_provisioning, is_cross_site_mutation, is_foreign_origin, origin_matches_host,
            OperatorUser,
        };
        use super::integrations::BadgeQuery;
        use super::live_ws::{next_delta_frame, DeltaState};
        use super::probes::{is_tcp_target, MAX_TARGET_BYTES};
        use super::status::StatusSubscribeBody;
        use super::themes::{is_safe_segment, is_release_fresh, parse_github_repo};
        use super::uploads::{receive_chunk, Chunk};
        use crate::db::{Node, NodePatch, PingTask, StatusPageInput};

        async fn response_json(reply: impl IntoResponse, limit: usize) -> anyhow::Result<Value> {
            let response = reply.into_response();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), limit).await?;
            Ok(serde_json::from_slice(&body)?)
        }

        fn grouped(app: &App, name: &str, group: &str, public: bool, key: &str) -> anyhow::Result<i64> {
            let node = Node { name: name.into(), group: group.into(), public, ..Node::default() };
            app.db.create_node(&node, key)
        }

        async fn save_page(app: &Shared, id: Option<i64>, body: Value) -> anyhow::Result<crate::db::StatusPageRow> {
            let input = Json(serde_json::from_value(body)?);
            let saved = admin_save_status_page((Admin(app.clone()), id.map(Path)), Ok(input)).await.into_response();
            assert_eq!(saved.status(), StatusCode::OK);
            Ok(app.db.status_page_by_slug("demo")?.expect("saved demo page"))
        }

        async fn page_count(app: &Shared) -> anyhow::Result<usize> {
            let page = public_status_page(State(app.clone()), Path("demo".into())).await;
            let data = response_json(page, 65536).await?;
            Ok(data["nodes"].as_array().expect("page nodes").len())
        }

        fn site_app(site: &str) -> Shared {
            let mut app = App::isolated();
            app.web.site = site.to_owned();
            Shared::new(app)
        }

        fn same_origin_hdrs() -> HeaderMap {
            HeaderMap::from_iter([
                (header::ORIGIN, "https://panel.rustprobe.test".parse().unwrap()),
                (header::HeaderName::from_static("sec-fetch-site"), "same-origin".parse().unwrap()),
            ])
        }
    }

    @check {
        origin_and_cross_site_checks_enforce_boundaries {
            let with_site = |val: &str| {
                HeaderMap::from_iter([(header::HeaderName::from_static("sec-fetch-site"), val.parse().unwrap())])
            };
            for foreign in ["same-site", "cross-site", "none"] {
                assert!(is_cross_site_mutation(&Method::POST, &with_site(foreign)));
                assert!(is_cross_site_mutation(&Method::DELETE, &with_site(foreign)));
                assert!(!is_cross_site_mutation(&Method::GET, &with_site(foreign)));
            }
            assert!(!is_cross_site_mutation(&Method::POST, &with_site("same-origin")));
            assert!(is_foreign_origin(&with_site("same-site")));
            assert!(!is_foreign_origin(&with_site("same-origin")));
            assert!(!origin_matches_host("https://a.test:8443", "a.test:443"));
            assert!(origin_matches_host("https://a.test:443", "a.test"));
            assert!(origin_matches_host("http://a.test:80", "a.test"));
        }

        github_repo_and_release_ttl_checks {
            assert_eq!(parse_github_repo("https://github.com/GSDPGIT/rustprobe.git"), Some(("GSDPGIT", "rustprobe")));
            assert_eq!(parse_github_repo("https://github.com/a/b/tree/main"), Some(("a", "b")));
            assert_eq!(parse_github_repo("http://github.com/a/b"), None);
            assert_eq!(parse_github_repo("https://github.com/a/.."), None);
            assert!(is_safe_segment("v5.9.0") && !is_safe_segment("a/b"));

            let now = Utc::now().timestamp();
            assert!(!is_release_fresh(&crate::Releases::default(), now));
            assert!(is_release_fresh(&crate::Releases { read_at: now - 3600, hub: "5.9.0".into(), agent: "5.9.0".into() }, now));
            assert!(!is_release_fresh(&crate::Releases { read_at: now - 1200, hub: "5.9.0".into(), agent: String::new() }, now));
        }
    }

    @task {
        provisioning_guard_and_https_domain_checks {
            let app = site_app("https://panel.rustprobe.test");
            assert!(check_provisioning(&app, &same_origin_hdrs()).is_ok());

            for bad_origin in ["http://panel.rustprobe.test", "https://198.51.100.1", "null"] {
                let mut h = same_origin_hdrs();
                h.insert(header::ORIGIN, bad_origin.parse().unwrap());
                assert!(check_provisioning(&app, &h).is_err(), "{bad_origin}");
            }
            let mut no_origin = same_origin_hdrs();
            no_origin.remove(header::ORIGIN);
            assert!(check_provisioning(&app, &no_origin).is_err());

            for loopback in ["http://127.0.0.1:28080", "http://localhost:28080", "http://[::1]:28080"] {
                let mut h = same_origin_hdrs();
                h.insert(header::ORIGIN, loopback.parse().unwrap());
                assert!(check_provisioning(&app, &h).is_ok());
                assert!(check_provisioning(&site_app(""), &h).is_err());
            }
            assert!(https_domain("https://198.51.100.2").is_none());
            assert!(https_domain("https://panel.rustprobe.test/sub").is_none());
            assert!(https_domain("https://panel.rustprobe.test").is_some());
        }

        probe_target_and_interval_validation {
            for bad_t in ["2606:4700:4700::1111", ":443", "a.test:", "1.1.1.1", "1.1.1.1:0"] {
                assert!(!is_tcp_target(bad_t), "{bad_t}");
            }
            for ok_t in ["1.1.1.1:443", "[2606:4700:4700::1111]:443", "a.test:80"] {
                assert!(is_tcp_target(ok_t), "{ok_t}");
            }

            let app = Shared::new(App::isolated());
            let long = format!("{}:443", "a".repeat(MAX_TARGET_BYTES));
            for (name, target, interval, expected) in [
                (" Edge ", "1.1.1.1:443 ", 60, StatusCode::OK),
                ("x", long.as_str(), 60, StatusCode::BAD_REQUEST),
                ("x", "1.1.1.1:443", 0, StatusCode::BAD_REQUEST),
            ] {
                let task = PingTask { name: name.into(), target: target.into(), interval, ..PingTask::default() };
                assert_eq!(task.id, 0);
                let response = save_ping_task(Admin(app.clone()), Json(task)).await;
                assert_eq!(response.status(), expected, "target={target}, interval={interval}");
                let tasks = app.db.ping_tasks().expect("query saved probes");
                assert_eq!(tasks.len(), 1);
                assert_eq!(tasks[0].name, "Edge");
                assert_eq!(tasks[0].target, "1.1.1.1:443");
            }
        }

        chunk_upload_alignment_and_truncation {
            let dir = crate::TempDir::new("api-chunk");
            let path = dir.0.join("part.bin");
            let file = path.to_str().expect("temporary path");
            for (offset, total, bytes, size, content) in [
                (0, 6, "abc", Some(3), "abc"),
                (3, 6, "def", Some(6), "abcdef"),
                (9, 12, "x", None, "abcdef"),
                (0, 2, "hi", Some(2), "hi"),
            ] {
                let result = receive_chunk(file, &Chunk { offset, total }, 1024, Body::from(bytes)).await;
                assert_eq!(result.ok(), size, "chunk starting at {offset}");
                assert_eq!(std::fs::read(&path).unwrap(), content.as_bytes());
            }
        }
    }

    @task(app = Shared::new(App::isolated())) {
        regression_page_metadata_keeps_scope_until_explicit_clear {
            for (name, group, public) in [("A", "one", true), ("B", "two", true), ("C", "one", false)] {
                grouped(&app, name, group, public, &format!("fixture-{name}"))?;
            }
            let page = save_page(&app, None, json!({
                "slug": "demo", "title": "Before", "groups": "one", "node_ids": []
            })).await?;
            let before = page_count(&app).await?;
            let listing = admin_list_status_pages(Admin(app.clone())).await;
            assert_eq!(listing.headers()[header::CACHE_CONTROL], "no-store");
            let pages = response_json(listing, 65536).await?;
            assert_eq!(pages["pages"][0]["revision"], page.revision()?);
            let updated = save_page(&app, Some(page.id), json!({
                "base_revision": pages["pages"][0]["revision"],
                "slug": "demo", "title": "After", "subtitle": "", "logo_url": "", "custom_domain": "",
                "node_ids": [], "nodes": [], "show_hardware": false, "show_matrix": true
            })).await?;
            let after = page_count(&app).await?;
            assert_eq!((before, after), (1, 1));
            assert_eq!(updated.groups, "one");
            let stale = Query(status::StatusReview { revision: Some(page.revision()?) });
            let refused = admin_delete_status_page((Admin(app.clone()), Path(page.id)), stale).await;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
            save_page(&app, Some(page.id), json!({
                "slug": "demo", "title": "All public", "groups": [], "node_ids": []
            })).await?;
            assert_eq!(page_count(&app).await?, 2);
            let current = app.db.status_page_by_slug("demo")?.unwrap();
            let reviewed = Query(status::StatusReview { revision: Some(current.revision()?) });
            let removed = admin_delete_status_page((Admin(app.clone()), Path(page.id)), reviewed).await;
            assert!(removed.status().is_success());
        }

        custom_host_keeps_the_public_projection_and_cors {
            grouped(&app, "exposed", "one", true, "fixture-east")?;
            grouped(&app, "hidden", "one", false, "fixture-west")?;
            save_page(&app, None, json!({
                "slug": "demo", "title": "Status", "custom_domain": "status.example.com",
                "groups": "one", "node_ids": [], "show_matrix": false
            })).await?;
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, "STATUS.example.com.:443".parse()?);
            let reply = status_page_by_host((State(app.clone()), headers)).await.into_response();
            assert_eq!(reply.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
            let page = response_json(reply, 65536).await?;
            assert_eq!(page["page"]["slug"], "demo");
            assert_eq!(page["nodes"].as_array().expect("nodes").len(), 1);
            let empty = status_page_by_host((State(app), HeaderMap::new())).await.into_response();
            assert_eq!(empty.status(), StatusCode::NOT_FOUND);
            assert_eq!(empty.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        }

        incident_node_scope_distinguishes_omission_and_clear {
            let mut id = None;
            let mut previous = None;
            for (payload, expected) in [
                (json!({"title":"Investigate", "node_ids":[3, 7]}), vec![3, 7]),
                (json!({"title":"Edited"}), vec![3, 7]),
                (json!({"title":"Retargeted", "node_ids":[5]}), vec![5]),
                (json!({"title":"Cleared", "node_ids":[]}), vec![]),
            ] {
                let mut edit = payload;
                if let Some(revision) = &previous { edit["base_revision"] = json!(revision); }
                let body = Json(serde_json::from_value(edit)?);
                let res = admin_save_incident((Admin(app.clone()), id.map(Path)), Ok(body)).await.into_response();
                assert_eq!(res.status(), StatusCode::OK, "incident {id:?}");
                let incidents = app.db.incidents()?;
                assert_eq!(incidents.len(), 1);
                assert_eq!(incidents[0].node_ids, expected);
                id = Some(incidents[0].id);
                let listing = admin_list_incidents(Admin(app.clone())).await;
                assert_eq!(listing.headers()[header::CACHE_CONTROL], "no-store");
                let listed = response_json(listing, 65536).await?;
                let current = &listed["incidents"][0];
                assert_eq!(current["revision"], incidents[0].revision()?);
                assert_eq!(current["title"], incidents[0].title);
                assert!(serde_json::to_value(&incidents[0])?.get("revision").is_none());
                if let Some(revision) = previous {
                    let request = Query(status::StatusReview { revision: Some(revision) });
                    let refused = admin_delete_incident((Admin(app.clone()), Path(incidents[0].id)), request).await;
                    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
                }
                previous = Some(incidents[0].revision()?);
            }
            let request = Query(status::StatusReview { revision: previous });
            let removed = admin_delete_incident((Admin(app.clone()), Path(id.unwrap())), request).await;
            assert!(removed.status().is_success());
            assert!(app.db.incidents()?.is_empty());
        }

        regression_failed_settings_rollback_cache_and_database {
            let db = &app.db;
            db.set("public_page", "on").unwrap();
            db.replace_password("before").unwrap();
            db.create_session("existing", Utc::now().timestamp() + 300).unwrap();
            db.set("retention_days", "30").unwrap();
            let save = |values| {
                let call = save_settings(Admin(app.clone()), HeaderMap::new(), Json(values));
                async move { call.await.into_response() }
            };
            db.execute_for_test("CREATE TEMP TRIGGER stop_test BEFORE INSERT ON setting
          WHEN NEW.key='retention_days' BEGIN SELECT RAISE(ABORT,'fixture failure'); END;");
            let res = save(json!({"admin_password": "test-settings-rollback", "public_page": "off", "retention_days": "7"})).await;
            let cached = db.get("public_page").unwrap();
            db.execute_for_test("DROP TRIGGER stop_test");
            let reloaded = db.auth_setting("public_page").unwrap().unwrap();
            let days = db.get("retention_days").unwrap();
            assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(db.get("admin_password_hash").as_deref(), Some("before"));
            assert_eq!(db.sessions().unwrap()[0].0, "existing");
            assert_eq!((cached.as_str(), reloaded.as_str(), days.as_str()), ("on", "on", "30"));

            // Even the last write (issuing the replacement session) must roll back all earlier edits.
            db.execute_for_test(
                "CREATE TEMP TRIGGER stop_session BEFORE INSERT ON session
             BEGIN SELECT RAISE(ABORT, 'fixture session failure'); END;",
            );
            let change = || save(json!({"admin_password": "replacement-fixture", "retention_days": "7"}));
            let failed = change().await;
            assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(db.auth_setting("retention_days").unwrap().as_deref(), Some("30"));
            assert_eq!(db.sessions().unwrap()[0].0, "existing");
            db.execute_for_test("DROP TRIGGER stop_session");
            let success = change().await;
            assert_eq!(success.status(), StatusCode::OK);
            assert!(success.headers().contains_key(header::SET_COOKIE));
            assert_eq!(db.get("retention_days").as_deref(), Some("7"));
            let sessions = db.sessions().unwrap();
            assert_eq!(sessions.len(), 1);
            assert_ne!(sessions[0].0, "existing");
        }

        batch_mutes_are_deduplicated_scoped_and_atomic {
            let create = |name: &str| {
                let node = Node { name: name.into(), group: name.into(), ..Default::default() };
                app.db.create_node(&node, name).unwrap()
            };
            let east = create("east");
            let west = create("west");
            let apply = |ids: Vec<i64>| {
                let actor = OperatorUser(crate::db::SessionMeta {
                    expires_at: i64::MAX,
                    user_id: 2,
                    username: "test-operator".into(),
                    role: "operator".into(),
                    allowed_groups: "East".into(),
                });
                let body = serde_json::from_value(json!({
                    "ids": ids, "action": "set_mute", "mute_until": 500
                })).unwrap();
                let request = (actor, State(app.clone()));
                async move { batch_nodes_as(request, Ok(Json(body))).await.into_response() }
            };
            assert_eq!(apply(vec![]).await.status(), StatusCode::BAD_REQUEST);
            assert_eq!(apply(vec![east, west]).await.status(), StatusCode::FORBIDDEN);
            assert_eq!(apply(vec![east, 999]).await.status(), StatusCode::NOT_FOUND);
            assert_eq!(app.db.node(east).unwrap().unwrap().mute_until, 0);
            let saved = apply(vec![east, east]).await;
            assert_eq!(saved.status(), StatusCode::OK);
            let response = response_json(saved, 1024).await.expect("batch update response");
            assert_eq!(response["affected"], 1);
            assert_eq!(app.db.node(east).unwrap().unwrap().mute_until, 500);
            assert_eq!(app.db.node(west).unwrap().unwrap().mute_until, 0);
        }

        delta_stream_emits_snapshot_then_minimal_delta_and_removal {
            let id = app.db.seed_node("hk-1", true, "tok-1");
            let mut stream = DeltaState::default();
            let mut next = || {
                let wire = next_delta_frame(&app, false, &mut stream);
                serde_json::from_str::<Value>(&wire).expect("valid delta")
            };
            let snap = next();
            assert_eq!(snap["type"], "snapshot");
            assert_eq!(snap["nodes"].as_array().unwrap().len(), 1);

            let quiet = next();
            assert_eq!(quiet["type"], "delta");
            assert!(quiet["upserts"].as_array().unwrap().is_empty());

            app.db.delete_node(id).expect("delete test node");
            super::invalidate_snapshot(&app);
            let removed = next();
            assert_eq!(removed["removed"], json!([id]));
        }

        delayed_webhook_cannot_join_a_replacement_page {
            let page = StatusPageInput { slug: "edge".into(), title: "Edge".into(), ..Default::default() };
            let old = app.db.create_status_page(&page)?;
            app.db.delete_status_page(old, None)?;
            app.db.create_status_page(&page)?;
            let peer = ConnectInfo(SocketAddr::from(([192, 0, 2, 12], 40000)));
            let request = serde_json::from_value(json!({
                "target": "https://hooks.example.com/queued", "page_id": old
            }))?;
            let response = subscribe_status_page(
                (State(app.clone()), peer, HeaderMap::new()), Path("edge".into()), Ok(Json(request)),
            ).await.into_response();
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert!(app.db.status_subscribers(None)?.is_empty());
        }

        status_subscriptions_dedup_and_badges_escape_xml {
            let page = StatusPageInput { slug: "edge".into(), title: "Edge".into(), ..StatusPageInput::default() };
            app.db.create_status_page(&page)?;
            let peer = ConnectInfo(SocketAddr::from(([198, 51, 100, 77], 40000)));
            let call = |target: &str| {
                subscribe_status_page(
                    (State(app.clone()), peer, HeaderMap::new()),
                    Path("edge".into()),
                    Ok(Json(StatusSubscribeBody { kind: "webhook".into(), target: target.into(), page_id: None })),
                )
            };
            let subscribe = || call("https://hooks.example.com/fixture-12345");
            let b1 = response_json(subscribe().await, usize::MAX).await?;
            let b2 = response_json(subscribe().await, usize::MAX).await?;
            assert_eq!(b1["id"], b2["id"]);
            let listing = admin_list_status_subscribers(Admin(app.clone())).await;
            let data = response_json(listing, 65536).await?;
            let sub = &data["subscribers"][0];
            assert!(!data.to_string().contains("fixture-12345"));
            assert!(sub["target_mask"].as_str().unwrap().contains("hooks.example.com"));
            assert!(sub.get("target").is_none() && sub.get("target_enc").is_none());
            assert_eq!(sub["revision"].as_str().map(str::len), Some(64));
            let subscriber = (Admin(app.clone()), Path(sub["id"].as_i64().unwrap()));
            let stale = Query(status::StatusReview { revision: Some(String::new()) });
            let rejected = admin_delete_status_subscriber(subscriber, stale).await;
            assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
            let subscriber = (Admin(app.clone()), Path(sub["id"].as_i64().unwrap()));
            let current = Query(status::StatusReview { revision: Some(sub["revision"].as_str().unwrap().into()) });
            assert!(admin_delete_status_subscriber(subscriber, current).await.status().is_success());
            assert!(app.db.status_subscribers(None)?.is_empty());

            let svg_resp = badge_summary(
                State(app.clone()),
                Query(BadgeQuery { theme: Some("light".into()), label: Some("<script>x</script>".into()) }),
            )
            .await;
            assert_eq!(svg_resp.status(), StatusCode::OK);
            let bytes = to_bytes(svg_resp.into_body(), usize::MAX).await?;
            let svg_text = std::str::from_utf8(&bytes)?;
            assert!(!svg_text.contains("<script>"));
            assert!(svg_text.contains("&lt;script&gt;"));

            let nid = grouped(&app, "tokyo", "jp", true, "tok-jp")?;
            let op = OperatorUser(crate::db::SessionMeta {
                expires_at: i64::MAX,
                user_id: 2,
                username: "op".into(),
                role: "operator".into(),
                allowed_groups: "us".into(),
            });
            let denied = update_node_as(
                ((op, State(app)), Path(nid)),
                Ok(Json(NodePatch { mute_until: Some(100), ..Default::default() })),
            )
            .await.into_response();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        }
    }
}
