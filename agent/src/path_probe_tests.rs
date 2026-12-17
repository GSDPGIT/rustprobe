//! Loopback fixtures for authenticated transport and bounded measurements.

use super::*;

fn alias(index: usize) -> String {
    format!("node-{index}")
}

fn shared_key(link: usize) -> [u8; 32] {
    [u8::try_from(link + 1).unwrap(); 32]
}

async fn chain(count: usize) -> (Arc<Node>, TcpListener, Arc<Node>, JoinSet<()>) {
    let mut listeners = Vec::new();
    for _ in 0..count {
        listeners.push(TcpListener::bind("127.0.0.1:0").await.unwrap());
    }
    let addresses: Vec<_> = listeners.iter().map(|socket| socket.local_addr().unwrap()).collect();
    let mut nodes = Vec::new();
    for (index, address) in addresses.iter().enumerate() {
        let mut peers = serde_json::Map::new();
        for neighbor in [index.checked_sub(1), Some(index + 1)].into_iter().flatten() {
            if let Some(remote) = addresses.get(neighbor) {
                peers.insert(alias(neighbor), serde_json::json!({
                    "address": remote,
                    "source": address.ip(),
                    "key": base64::engine::general_purpose::STANDARD.encode(shared_key(index.min(neighbor))),
                }));
            }
        }
        let config = serde_json::json!({ "alias": alias(index), "listen": [address], "peers": peers });
        let (node, _) = decode_config(&config.to_string()).unwrap();
        nodes.push(Arc::new(node));
    }
    let exit = listeners.pop().unwrap();
    let leaf = nodes.pop().unwrap();
    let mut tasks = JoinSet::new();
    for (listener, node) in listeners.into_iter().zip(&nodes) {
        tasks.spawn(accept(listener, Arc::clone(node), Arc::new(Semaphore::new(4))));
    }
    (Arc::clone(&nodes[0]), exit, leaf, tasks)
}

fn command(hops: usize, mode: &str) -> Command {
    Command {
        id: "fixture".to_owned(),
        route: (0..hops).map(alias).collect(),
        dest: "cloudflare".to_owned(),
        mode: mode.to_owned(),
    }
}

#[derive(Debug, Clone, Copy)]
enum FixtureResponse {
    Latency,
    FullDownload,
    Partial,
    WrongMode,
    Oversized,
    WrongSample,
}

async fn leaf_response(listener: TcpListener, node: Arc<Node>, mode: &str, response: FixtureResponse) {
    let (mut stream, source) = timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
    let local = listener.local_addr().unwrap();
    let incoming = authenticate(&mut stream, &node, local.ip(), source.ip()).await.unwrap();
    let final_index: usize = node.alias.strip_prefix("node-").unwrap().parse().unwrap();
    assert_eq!(incoming.request.source, alias(final_index - 1));
    assert_eq!(incoming.request.route, std::slice::from_ref(&node.alias));
    assert_eq!(incoming.request.dest, "cloudflare");
    assert_eq!(incoming.request.mode, mode);
    let peer = &node.peers[&incoming.request.source];
    let mut reply = Reply {
        remote: Some(Remote {
            socket: &mut stream,
            key: &peer.key,
            challenge: incoming.challenge,
            request_mac: incoming.request_mac,
            sample: SampleStream::for_link(&peer.key, &incoming.challenge, &incoming.request_mac),
        }),
        header: None,
        written: 0,
        body_start: None,
    };
    match response {
        FixtureResponse::Latency | FixtureResponse::WrongMode => reply.latency(23_000).await.unwrap(),
        FixtureResponse::FullDownload | FixtureResponse::Partial => {
            reply.download(MAX_DOWNLOAD_BYTES).await.unwrap();
            let to_write = match response {
                FixtureResponse::Partial => MAX_DOWNLOAD_BYTES / 2,
                _ => MAX_DOWNLOAD_BYTES,
            };
            assert!(reply.sample(SAMPLE_CHUNK + 1).await.is_err());
            assert_eq!(reply.written, 0);
            let mut remaining = to_write as usize;
            while remaining > 0 {
                let chunk = remaining.min(SAMPLE_CHUNK);
                reply.sample(chunk).await.unwrap();
                remaining -= chunk;
            }
        }
        FixtureResponse::Oversized => {
            assert!(reply.download(MAX_DOWNLOAD_BYTES + 1).await.is_err());
            assert!(reply.header.is_none());
            reply.send(Header::Download(MAX_DOWNLOAD_BYTES + 1)).await.unwrap();
        }
        FixtureResponse::WrongSample => {
            reply.download(SAMPLE_CHUNK as u32).await.unwrap();
            let remote = reply.remote.as_mut().unwrap();
            let mut wrong = [0; SAMPLE_CHUNK];
            wrong[0] = remote.sample.next() ^ 0xff;
            remote.socket.write_all(&wrong).await.unwrap();
        }
    }
}

async fn run_fixture(
    hops: usize,
    mode: &'static str,
    response: FixtureResponse,
    seconds: u64,
) -> (Arc<Node>, JoinSet<()>, Measurement) {
    let (start, listener, leaf, chain) = chain(hops).await;
    let fixture = tokio::spawn(leaf_response(listener, leaf, mode, response));
    let result = timeout(Duration::from_secs(seconds), start.measure(&command(hops, mode))).await.unwrap();
    fixture.await.unwrap();
    (start, chain, result)
}

scenarios!(@group task {
    latency_traverses_each_selected_peer_on_two_three_and_four_node_routes {
        for hops in 2..=4 {
            let (_start, _chain, result) = run_fixture(hops, "latency", FixtureResponse::Latency, 5).await;
            assert_eq!(result.error, None);
            assert_eq!(result.exit_rtt_us, Some(23_000));
            assert!(result.end_to_end_us.unwrap() > 0);
            assert!(result.bytes.is_none());
        }
    }
    four_node_download_transfers_exact_bounded_synthetic_payload {
        let hops = 4;
        let (start, _chain, result) = run_fixture(hops, "download", FixtureResponse::FullDownload, 8).await;
        assert_eq!(result.error, None);
        assert_eq!(result.bytes, Some(MAX_DOWNLOAD_BYTES));
        assert!(result.elapsed_us.unwrap() > 0);
        assert!(result.exit_rtt_us.is_none());
        assert_eq!(start.measure(&command(hops, "download")).await.error, Some("busy"));
    }
    authenticated_download_checks_framing_and_rejects_incomplete_samples {
        for (kind, expected) in [
            (FixtureResponse::Partial, "incomplete"),
            (FixtureResponse::WrongMode, "peer_auth"),
            (FixtureResponse::Oversized, "peer_auth"),
            (FixtureResponse::WrongSample, "incomplete"),
        ] {
            let (_start, _chain, result) = run_fixture(3, "download", kind, 5).await;
            assert_eq!(result.error, Some(expected));
            assert!(result.bytes.is_none());
        }
    }
});

scenarios!(@group check {
    authenticator_is_bound_to_fresh_challenge_exact_request_and_role {
        let key = hmac::Key::new(hmac::HMAC_SHA256, &shared_key(0));
        let challenge = [1; 32];
        let next_challenge = [2; 32];
        let request = b"test authenticated request";
        let tag = AuthInput::new(1, &challenge, &[request]).sign(&key);
        assert!(AuthInput::new(1, &challenge, &[request]).verifies(&key, tag.as_ref()));
        assert!(!AuthInput::new(1, &next_challenge, &[request]).verifies(&key, tag.as_ref()));
        assert!(!AuthInput::new(1, &challenge, &[b"different request"]).verifies(&key, tag.as_ref()));
        assert!(!AuthInput::new(2, &challenge, &[request]).verifies(&key, tag.as_ref()));

        let link_bytes = |challenge: &[u8; 32], tag: &[u8]| -> [u8; 32] {
            let mut sample = SampleStream::for_link(&key, challenge, tag);
            std::array::from_fn(|_| sample.next())
        };
        let original = link_bytes(&challenge, tag.as_ref());
        assert_ne!(original, link_bytes(&next_challenge, tag.as_ref()));
        let different_tag = AuthInput::new(1, &challenge, &[b"different request"]).sign(&key);
        assert_ne!(original, link_bytes(&challenge, different_tag.as_ref()));
    }
    configuration_admits_only_unique_named_neighbors_on_explicit_private_links {
        let secret = base64::engine::general_purpose::STANDARD.encode([1; 32]);
        let local = "10.20.0.2:28181";
        let neighbor = serde_json::json!({ "address": "10.20.0.1:28181", "source": "10.20.0.2", "key": secret });
        let config = |listen: &str, peers: serde_json::Value| {
            let doc = serde_json::json!({ "alias": "hk", "listen": [listen], "peers": peers });
            doc.to_string()
        };
        let known = || serde_json::json!({"sh": neighbor.clone()});

        assert!(decode_config(&config(local, known())).is_ok());
        assert!(decode_config(&config("0.0.0.0:28181", known())).is_err());
        assert!(decode_config(&config("8.8.8.8:28181", known())).is_err());
        let mut wrong_source = known();
        wrong_source["sh"]["source"] = serde_json::json!("10.20.0.3");
        assert!(decode_config(&config(local, wrong_source)).is_err());
        let mut public_peer = known();
        public_peer["sh"]["address"] = serde_json::json!("1.1.1.1:28181");
        assert!(decode_config(&config(local, public_peer)).is_err());
        let duplicate =
            format!(r#"{{"alias":"hk","listen":["{local}"],"peers":{{"sh":{neighbor},"sh":{neighbor}}}}}"#);
        assert!(decode_config(&duplicate).is_err());
    }
    public_links_require_opt_in_and_keep_exact_inbound_addresses {
        let key = base64::engine::general_purpose::STANDARD.encode([9; 32]);
        let config = |public: bool, local: &str, address: &str, origin: &str| {
            let source: IpAddr = local.parse::<SocketAddr>().unwrap().ip();
            let doc = serde_json::json!({
                "alias": "entry",
                "allow_public": public,
                "listen": [local],
                "peers": { "relay": { "address": address, "source": source, "allow_from": origin, "key": key } }
            });
            doc.to_string()
        };

        let local = "10.20.0.1:28181";
        let remote = "9.9.9.9:28181";
        let received = "8.8.4.4";
        assert!(decode_config(&config(false, local, remote, received)).is_err());
        assert!(decode_config(&config(false, local, "10.20.0.2:28181", received)).is_err());
        let (node, _) = decode_config(&config(true, local, remote, received)).unwrap();
        let peer = &node.peers["relay"];
        assert_eq!(peer.candidates[0].address, remote.parse::<SocketAddr>().unwrap());
        assert!(peer.accepts("10.20.0.1".parse().unwrap(), received.parse().unwrap()));
        assert!(!peer.accepts("10.20.0.1".parse().unwrap(), peer.candidates[0].address.ip()));
        assert!(!peer.accepts("10.20.0.2".parse().unwrap(), received.parse().unwrap()));

        let links = serde_json::json!({
            "alias": "entry",
            "allow_public": true,
            "listen": [local],
            "peers": { "relay": {
                "key": base64::engine::general_purpose::STANDARD.encode([10; 32]),
                "links": [
                    { "address": remote, "source": "10.20.0.1" },
                    { "address": "10.20.0.2:28181", "source": "10.20.0.1" }
                ]
            }}
        });
        let (preferred, _) = decode_config(&links.to_string()).unwrap();
        assert_eq!(preferred.peers["relay"].candidates[0].address.ip(), "10.20.0.2".parse::<IpAddr>().unwrap());
        assert_eq!(preferred.peers["relay"].candidates[1].address, remote.parse::<SocketAddr>().unwrap());

        assert!(decode_config(&config(true, "8.8.8.8:28181", remote, received)).is_ok());
        let v6_ok = decode_config(&config(true, "[2606:4700::1]:28181", "[2001:4860::1]:28181", "2001:4860::2"));
        assert!(v6_ok.is_ok());
        assert!(decode_config(&config(true, local, remote, "::1")).is_err());
        assert!(decode_config(&config(true, local, remote, "0.0.0.0")).is_err());
        for invalid in ["0.0.0.0:28181", "224.0.0.1:28181", "169.254.169.254:80", "192.0.2.1:28181"] {
            assert!(decode_config(&config(true, local, invalid, received)).is_err(), "{invalid}");
        }
    }
});

scenarios!(@group task {
    fixed_tcp_forwarder_can_rewrite_the_observed_peer_address {
        for allowed in [true, false] {
            let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let forwarded = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let entry_address = entry.local_addr().unwrap();
            let forward_address = forwarded.local_addr().unwrap();
            let backend_address = backend.local_addr().unwrap();
            let shared = base64::engine::general_purpose::STANDARD.encode([9; 32]);

            let unreachable = {
                let bound = TcpListener::bind("127.0.0.1:0").await.unwrap();
                bound.local_addr().unwrap()
            };
            let config = serde_json::json!({
                "alias": alias(0),
                "allow_public": true,
                "listen": [entry_address],
                "peers": { alias(1): { "key": shared, "links": [
                    { "address": unreachable, "source": "127.0.0.1" },
                    { "address": forward_address, "source": "127.0.0.1" }
                ] } }
            });
            let (start, _) = decode_config(&config.to_string()).unwrap();

            let config = serde_json::json!({
                "alias": alias(1),
                "allow_public": true,
                "listen": [backend_address],
                "peers": { alias(0): { "address": "127.0.0.2:28181", "source": "127.0.0.1",
                    "allow_from": if allowed { "127.0.0.1" } else { "127.0.0.2" }, "key": shared } }
            });
            let (end, _) = decode_config(&config.to_string()).unwrap();

            let mut tasks = JoinSet::new();
            tasks.spawn(accept(backend, Arc::new(end), Arc::new(Semaphore::new(4))));
            tasks.spawn(async move {
                let (mut incoming, _) = forwarded.accept().await.unwrap();
                let mut upstream = TcpStream::connect(backend_address).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream).await;
            });
            let mut command = command(2, "latency");
            // An unknown target is rejected by the authenticated exit, without
            // opening a real public connection in this regression test.
            command.dest = "unconfigured".into();
            let result = timeout(Duration::from_secs(5), start.measure(&command)).await.unwrap();
            let expected = if allowed { "exit_failed" } else { "peer_unreachable" };
            assert_eq!(result.error, Some(expected));
        }
    }
    an_invalid_authenticated_candidate_does_not_fall_back {
        let entry = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let untrusted = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fallback = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = entry.local_addr().unwrap();
        let untrusted_address = untrusted.local_addr().unwrap();
        let fallback_address = fallback.local_addr().unwrap();
        let key = base64::engine::general_purpose::STANDARD.encode([11; 32]);
        let config = serde_json::json!({
            "alias": alias(0), "allow_public": true, "listen": [listen],
            "peers": { alias(1): { "key": key, "links": [
                { "address": untrusted_address, "source": "127.0.0.1" },
                { "address": fallback_address, "source": "127.0.0.1" }
            ]}}
        });
        let (start, _) = decode_config(&config.to_string()).unwrap();

        let forged = tokio::spawn(async move {
            let (mut stream, _) = untrusted.accept().await.unwrap();
            stream.write_all(&[7; 32]).await.unwrap();
            let body_len = usize::from(stream.read_u16().await.unwrap());
            let mut request = vec![0; body_len + 32];
            stream.read_exact(&mut request).await.unwrap();
            stream.write_all(&[0; 41]).await.unwrap();
        });

        let result = timeout(Duration::from_secs(2), start.measure(&command(2, "latency"))).await.unwrap();
        forged.await.unwrap();
        assert_eq!(result.error, Some("peer_auth"));
        assert!(timeout(Duration::from_millis(50), fallback.accept()).await.is_err());
    }
});
