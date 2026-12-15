//! Opt-in measurements across locally configured Agent peers. The wire accepts
//! a finite probe operation and forwards timing plus generated sample bytes.
use crate::transport::*;
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::Path,
    sync::Mutex,
};

use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose, Engine};
use ring::{
    hmac,
    rand::{self, SecureRandom},
};
use serde::{
    de::{self, MapAccess, Visitor},
    Deserializer,
};
use tokio::{
    net::{TcpListener, TcpSocket},
    sync::Semaphore,
    task::JoinSet,
    time::{timeout, Instant},
};

use crate::path_exit::{public_ip, ExitTargets};

pub(crate) const MAX_DOWNLOAD_BYTES: u32 = 2 * 1024 * 1024;
const MAX_HOPS: usize = 4;
const MAX_PEERS: usize = 24;
const MAX_PACKET: usize = 512;
const MAX_CONFIG: u64 = 16 * 1024;
const HANDSHAKE: Duration = Duration::from_secs(4);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const CHALLENGE_TIMEOUT: Duration = Duration::from_millis(700);
const MAX_LINKS_PER_PEER: usize = 3;
const ROUND: Duration = Duration::from_secs(29);
const SAMPLE_CHUNK: usize = 8192;
const DOMAIN: &[u8] = b"RustProbe path measurement v1";

#[derive(Clone, Serialize)]
pub(crate) struct TargetCapability {
    pub id: String,
    pub download: bool,
}

#[derive(Serialize)]
pub(crate) struct Capability {
    alias: String,
    targets: Vec<TargetCapability>,
}

// The Hub envelope has an id; each peer envelope has a source. Keep
// identical route fields without accepting the other envelope's identity.
macro_rules! path_envelope {
    ($vis:vis $name:ident, $identity:ident) => {
        #[derive(Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        $vis struct $name {
            $vis $identity: String,
            route: Vec<String>,
            target: String,
            mode: String,
        }
    };
}

path_envelope!(pub(crate) Command, id);
path_envelope!(Request, source);

// Peer codes are part of the wire format, not declaration order.
macro_rules! faults {
    ($($code:literal => $variant:ident: $label:literal,)+) => {
        #[derive(Debug, Clone, Copy, Eq, PartialEq)]
        #[repr(u8)]
        enum Fault { $($variant = $code,)+ }

        impl Fault {
            fn code(self) -> u64 {
                self as u64
            }

            fn name(self) -> &'static str {
                match self { $(Self::$variant => $label,)+ }
            }

            fn from_code(number: u64) -> Option<Self> {
                match number {
                    $($code => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

faults! {
    1 => Busy: "busy",
    2 => RouteUnconfigured: "route_unconfigured",
    3 => PeerUnreachable: "peer_unreachable",
    4 => PeerAuth: "peer_auth",
    5 => ExitFailed: "exit_failed",
    6 => Incomplete: "incomplete",
    7 => Timeout: "timeout",
    8 => BadRequest: "bad_request",
}

#[derive(Serialize)]
pub(crate) struct Report {
    pub id: String,
    pub result: Measurement,
}

#[derive(Default, Serialize)]
pub(crate) struct Measurement {
    end_to_end_us: Option<u64>,
    exit_rtt_us: Option<u64>,
    bytes: Option<u32>,
    elapsed_us: Option<u64>,
    error: Option<&'static str>,
}

impl Measurement {
    pub(crate) fn busy() -> Self {
        Self::failure(Fault::Busy)
    }

    fn failure(fault: Fault) -> Self {
        Self { error: Some(fault.name()), ..Self::default() }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    alias: String,
    listen: Vec<SocketAddr>,
    #[serde(default)]
    allow_public: bool,
    #[serde(default, deserialize_with = "decode_peers")]
    peers: HashMap<String, PeerConfig>,
    #[serde(default)]
    targets: ExitTargets,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum PeerConfig {
    Legacy { address: SocketAddr, source: IpAddr, allow_from: Option<IpAddr>, key: String },
    Candidates { links: Vec<PeerLink>, key: String },
}

impl PeerConfig {
    fn into_links(self) -> (Vec<PeerLink>, String) {
        match self {
            Self::Legacy { address, source, allow_from, key } => {
                (vec![PeerLink { address, source, allow_from }], key)
            }
            Self::Candidates { links, key } => (links, key),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Hash, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PeerLink {
    address: SocketAddr,
    source: IpAddr,
    allow_from: Option<IpAddr>,
}

#[derive(Clone)]
struct Candidate {
    address: SocketAddr,
    source: IpAddr,
    allow_from: IpAddr,
}

impl Candidate {
    fn accepts(&self, local: IpAddr, remote: IpAddr) -> bool {
        local == self.source && remote == self.allow_from
    }
}

fn decode_peers<'de, D>(deserializer: D) -> Result<HashMap<String, PeerConfig>, D::Error>
where
    D: Deserializer<'de>,
{
    struct Peers;

    impl<'de> Visitor<'de> for Peers {
        type Value = HashMap<String, PeerConfig>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an object of individually named path peers")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut peers = HashMap::new();
            while let Some(alias) = map.next_key::<String>()? {
                if peers.len() >= MAX_PEERS || peers.contains_key(&alias) {
                    return Err(de::Error::custom("too many or duplicate path peers"));
                }
                peers.insert(alias, map.next_value()?);
            }
            Ok(peers)
        }
    }

    deserializer.deserialize_map(Peers)
}

struct Peer {
    candidates: Vec<Candidate>,
    key: hmac::Key,
}

impl Peer {
    fn accepts(&self, local: IpAddr, remote: IpAddr) -> bool {
        self.candidates.iter().any(|candidate| candidate.accepts(local, remote))
    }
}

pub(crate) struct Node {
    alias: String,
    peers: HashMap<String, Peer>,
    exit: ExitTargets,
    active: Semaphore,
    last_download: Mutex<Option<Instant>>,
}

pub(crate) struct Service {
    pub node: Arc<Node>,
    _listeners: JoinSet<()>,
}

pub(crate) fn valid_id(value: &str) -> bool {
    (1..=32).contains(&value.len())
        && value.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private() || v4.is_loopback() || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
    }
}

fn allowed_ip(ip: IpAddr, allow_public: bool) -> bool {
    private(ip) || (allow_public && public_ip(ip))
}

fn endpoint(addr: SocketAddr, allow_public: bool) -> bool {
    addr.port() != 0
        && allowed_ip(addr.ip(), allow_public)
        && !matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0 || v6.flowinfo() != 0)
}

fn decode_config(text: &str) -> Result<(Node, Vec<SocketAddr>)> {
    let config: Config =
        serde_json::from_str(text).map_err(|_| anyhow::anyhow!("invalid path JSON configuration"))?;
    ensure!(valid_id(&config.alias), "invalid path alias");
    ensure!(config.listen.len() <= MAX_HOPS, "too many path listeners");
    ensure!(
        config.listen.iter().all(|addr| endpoint(*addr, config.allow_public))
            && config.listen.iter().collect::<HashSet<_>>().len() == config.listen.len(),
        "path listeners must be unique explicit addresses (public IPs require allow_public)"
    );

    let mut peers = HashMap::with_capacity(config.peers.len());
    let mut used_keys = HashSet::new();
    for (alias, peer_config) in config.peers {
        ensure!(valid_id(&alias) && alias != config.alias, "invalid path peer alias");
        let (links, secret) = peer_config.into_links();
        ensure!(
            !links.is_empty() && links.len() <= MAX_LINKS_PER_PEER,
            "each path peer must have 1-3 link candidates"
        );
        ensure!(links.iter().collect::<HashSet<_>>().len() == links.len(), "duplicate path link candidate");

        let mut candidates = Vec::with_capacity(links.len());
        for link in links {
            let allow_from = link.allow_from.unwrap_or(link.address.ip());
            ensure!(
                endpoint(link.address, config.allow_public)
                    && allowed_ip(link.source, config.allow_public)
                    && allowed_ip(allow_from, config.allow_public)
                    && link.source.is_ipv4() == link.address.is_ipv4()
                    && link.source.is_ipv4() == allow_from.is_ipv4()
                    && config.listen.iter().filter(|local| local.ip() == link.source).count() == 1
                    && !config.listen.contains(&link.address),
                "invalid path link candidate address, source or allow_from"
            );
            candidates.push(Candidate { address: link.address, source: link.source, allow_from });
        }
        candidates.sort_by_key(|candidate| !private(candidate.address.ip()));

        let secret = general_purpose::STANDARD
            .decode(&secret)
            .map_err(|_| anyhow::anyhow!("path peer key must be a Base64-encoded 32-byte random key"))?;
        ensure!(
            secret.len() == 32 && used_keys.insert(secret.clone()),
            "path peer keys must be distinct 32-byte keys"
        );
        peers.insert(alias, Peer { candidates, key: hmac::Key::new(hmac::HMAC_SHA256, &secret) });
    }

    Ok((
        Node {
            alias: config.alias,
            peers,
            exit: config.targets,
            active: Semaphore::new(1),
            last_download: Mutex::new(None),
        },
        config.listen,
    ))
}

pub(crate) async fn open(path: &Path, optional: bool) -> Result<Option<Service>> {
    let info = match std::fs::symlink_metadata(path) {
        Ok(info) => info,
        Err(err) if optional && err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).context("inspect path probe configuration"),
    };
    ensure!(info.is_file() && info.len() <= MAX_CONFIG, "path probe config must be a small regular file");
    let file = {
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        options.open(path).context("read path probe configuration")?
    };
    let actual = file.metadata()?;
    ensure!(actual.is_file(), "path probe configuration is not a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let uid = actual.uid();
        ensure!(
            uid == 0 || uid == unsafe { libc::geteuid() },
            "path probe config must be owned by root or the agent user"
        );
        ensure!(actual.permissions().mode() & 0o027 == 0, "path probe config must be private (0600 or 0640)");
    }
    let mut text = String::new();
    file.take(MAX_CONFIG + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= MAX_CONFIG, "path probe config exceeds size limit");
    let (node, addresses) = decode_config(&text)?;
    let node = Arc::new(node);

    let mut sockets = Vec::with_capacity(addresses.len());
    for addr in addresses {
        let socket = if addr.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
        #[cfg(unix)]
        socket.set_reuseaddr(true)?;
        socket.bind(addr).context("bind path probe listener")?;
        sockets.push(socket.listen(8)?);
    }
    let incoming_slots = Arc::new(Semaphore::new(4));
    let mut listeners = JoinSet::new();
    for socket in sockets {
        listeners.spawn(accept(socket, Arc::clone(&node), Arc::clone(&incoming_slots)));
    }
    Ok(Some(Service { node, _listeners: listeners }))
}

fn valid_route(route: &[String], local: &str, target: &str, mode: &str) -> bool {
    (1..=MAX_HOPS).contains(&route.len())
        && route.first().is_some_and(|id| id == local)
        && route.iter().all(|id| valid_id(id))
        && route.iter().collect::<HashSet<_>>().len() == route.len()
        && valid_id(target)
        && matches!(mode, "latency" | "download")
}

async fn accept(listener: TcpListener, node: Arc<Node>, incoming_slots: Arc<Semaphore>) {
    let Ok(local) = listener.local_addr() else { return };
    let mut requests = JoinSet::new();
    loop {
        tokio::select! {
            Some(_) = requests.join_next() => {}
            accepted = listener.accept() => {
                let (stream, remote) = match accepted {
                    Ok(pair) => pair,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                };
                let allowed = node.peers.values().any(|peer| peer.accepts(local.ip(), remote.ip()));
                if allowed {
                    if let Ok(permit) = Arc::clone(&incoming_slots).try_acquire_owned() {
                        requests.spawn(serve(stream, local.ip(), remote.ip(), Arc::clone(&node), permit));
                    }
                }
            }
        }
    }
}

struct AuthInput {
    bytes: [u8; DOMAIN.len() + 1 + 32 + MAX_PACKET],
    length: usize,
}

impl AuthInput {
    fn new(role: u8, challenge: &[u8; 32], parts: &[&[u8]]) -> Self {
        let mut input = Self { bytes: [0; DOMAIN.len() + 1 + 32 + MAX_PACKET], length: 0 };
        for part in [DOMAIN, &[role], challenge.as_slice()].into_iter().chain(parts.iter().copied()) {
            let end = input.length + part.len();
            input.bytes[input.length..end].copy_from_slice(part);
            input.length = end;
        }
        input
    }

    fn sign(&self, key: &hmac::Key) -> hmac::Tag {
        hmac::sign(key, &self.bytes[..self.length])
    }

    fn verifies(&self, key: &hmac::Key, tag: &[u8]) -> bool {
        hmac::verify(key, &self.bytes[..self.length], tag).is_ok()
    }
}

/// Fixed pseudorandom bytes keep compressed transports from over-reporting
/// goodput. This generator provides test data, not cryptographic randomness.
struct Sample {
    state: u64,
    word: [u8; 8],
    offset: usize,
}

impl Sample {
    fn for_link(key: &hmac::Key, challenge: &[u8; 32], request_mac: &[u8]) -> Self {
        let tag = AuthInput::new(3, challenge, &[request_mac]).sign(key);
        let mut seed = [0; 8];
        seed.copy_from_slice(&tag.as_ref()[..8]);
        let state = u64::from_le_bytes(seed).max(1);
        Self { state, word: [0; 8], offset: 8 }
    }

    fn next(&mut self) -> u8 {
        if self.offset == self.word.len() {
            self.state ^= self.state << 13;
            self.state ^= self.state >> 7;
            self.state ^= self.state << 17;
            self.word = self.state.to_le_bytes();
            self.offset = 0;
        }
        let byte = self.word[self.offset];
        self.offset += 1;
        byte
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Header {
    Latency(u64),
    Download(u32),
    Error(Fault),
}

impl Header {
    fn encode(self) -> [u8; 9] {
        let (kind, value) = match self {
            Self::Latency(us) => (1, us),
            Self::Download(bytes) => (2, u64::from(bytes)),
            Self::Error(fault) => (3, fault.code()),
        };
        let mut data = [kind; 9];
        data[1..].copy_from_slice(&value.to_be_bytes());
        data
    }

    fn parse(data: [u8; 9]) -> Option<Self> {
        let value = u64::from_be_bytes(data[1..].try_into().ok()?);
        match (data[0], value) {
            (1, 0..=23_000_000) => Some(Self::Latency(value)),
            (2, 1..=2_097_152) => Some(Self::Download(u32::try_from(value).ok()?)),
            (3, code) => Some(Self::Error(Fault::from_code(code)?)),
            _ => None,
        }
    }
}

struct Remote<'a> {
    socket: &'a mut TcpStream,
    key: &'a hmac::Key,
    challenge: [u8; 32],
    request_mac: [u8; 32],
    sample: Sample,
}

pub(crate) struct Reply<'a> {
    remote: Option<Remote<'a>>,
    header: Option<Header>,
    written: u32,
    body_start: Option<Instant>,
}

impl Reply<'_> {
    async fn send(&mut self, header: Header) -> Result<()> {
        ensure!(self.header.is_none(), "path result header already sent");
        self.header = Some(header);
        if let Some(remote) = &mut self.remote {
            let data = header.encode();
            let tag = AuthInput::new(2, &remote.challenge, &[&remote.request_mac, &data]).sign(remote.key);
            let mut packet = [0; 41];
            packet[..9].copy_from_slice(&data);
            packet[9..].copy_from_slice(tag.as_ref());
            remote.socket.write_all(&packet).await?;
        }
        if matches!(header, Header::Download(_)) {
            self.body_start = Some(Instant::now());
        }
        Ok(())
    }

    pub(crate) async fn latency(&mut self, rtt_us: u64) -> Result<()> {
        self.send(Header::Latency(rtt_us)).await
    }

    pub(crate) async fn download(&mut self, bytes: u32) -> Result<()> {
        ensure!((1..=MAX_DOWNLOAD_BYTES).contains(&bytes), "sample is out of bounds");
        self.send(Header::Download(bytes)).await
    }

    pub(crate) async fn sample(&mut self, count: usize) -> Result<()> {
        ensure!(count <= SAMPLE_CHUNK, "path sample chunk exceeds buffer size");
        self.forward_sample(&mut [0; SAMPLE_CHUNK][..count]).await
    }

    async fn forward_sample(&mut self, bytes: &mut [u8]) -> Result<()> {
        let Some(Header::Download(total)) = self.header else { anyhow::bail!("sample header is missing") };
        let count = u32::try_from(bytes.len())?;
        ensure!(count > 0 && count <= total - self.written, "sample exceeds declared size");
        if let Some(remote) = &mut self.remote {
            for byte in bytes.iter_mut() {
                *byte = remote.sample.next();
            }
            remote.socket.write_all(bytes).await?;
        }
        self.written += count;
        Ok(())
    }
}

struct Incoming {
    request: Request,
    challenge: [u8; 32],
    request_mac: [u8; 32],
}

async fn authenticate(
    stream: &mut TcpStream,
    node: &Node,
    local: IpAddr,
    source: IpAddr,
) -> Result<Incoming> {
    let mut challenge = [0; 32];
    rand::SystemRandom::new().fill(&mut challenge).map_err(|_| anyhow::anyhow!("path nonce unavailable"))?;
    stream.write_all(&challenge).await?;
    let count = usize::from(stream.read_u16().await?);
    ensure!((1..=MAX_PACKET).contains(&count), "invalid path request size");
    let mut body = [0; MAX_PACKET];
    let body = &mut body[..count];
    stream.read_exact(body).await?;
    let mut request_mac = [0; 32];
    stream.read_exact(&mut request_mac).await?;
    let request: Request = serde_json::from_slice(body)?;
    let peer = node.peers.get(&request.source).context("unknown path peer")?;
    ensure!(peer.accepts(local, source), "incorrect path peer address");
    ensure!(
        AuthInput::new(1, &challenge, &[body]).verifies(&peer.key, &request_mac),
        "invalid path request tag"
    );
    Ok(Incoming { request, challenge, request_mac })
}

async fn serve(
    mut stream: TcpStream,
    local: IpAddr,
    source: IpAddr,
    node: Arc<Node>,
    _slot: tokio::sync::OwnedSemaphorePermit,
) {
    let _ = stream.set_nodelay(true);
    let Ok(Ok(incoming)) = timeout(HANDSHAKE, authenticate(&mut stream, &node, local, source)).await else {
        return;
    };
    let Some(peer) = node.peers.get(&incoming.request.source) else { return };
    let mut reply = Reply {
        remote: Some(Remote {
            socket: &mut stream,
            key: &peer.key,
            challenge: incoming.challenge,
            request_mac: incoming.request_mac,
            sample: Sample::for_link(&peer.key, &incoming.challenge, &incoming.request_mac),
        }),
        header: None,
        written: 0,
        body_start: None,
    };
    let Request { source, route, target, mode } = incoming.request;
    let dispatch = async {
        if route.len() >= MAX_HOPS || route.contains(&source) {
            return Err(Fault::BadRequest);
        }
        node.dispatch(&route, &target, &mode, &mut reply).await
    };
    let result = timeout(ROUND, dispatch).await.unwrap_or(Err(Fault::Timeout));
    if let Err(fault) = result {
        if reply.header.is_none() {
            let _ = timeout(Duration::from_secs(1), reply.send(Header::Error(fault))).await;
        }
    }
}

impl Node {
    pub(crate) fn capability(&self) -> Capability {
        Capability { alias: self.alias.clone(), targets: self.exit.capabilities() }
    }

    pub(crate) async fn measure(&self, command: &Command) -> Measurement {
        let mut reply = Reply { remote: None, header: None, written: 0, body_start: None };
        let start = Instant::now();
        if let Err(error) =
            timeout(ROUND, self.dispatch(&command.route, &command.target, &command.mode, &mut reply))
                .await
                .unwrap_or(Err(Fault::Timeout))
        {
            return Measurement::failure(error);
        }
        match reply.header {
            Some(Header::Latency(rtt)) => {
                let measured = micros(start);
                let (end_to_end_us, exit_rtt_us) = if command.route.len() == 1 {
                    (measured, rtt.min(measured))
                } else {
                    (measured.max(rtt), rtt)
                };
                Measurement {
                    end_to_end_us: Some(end_to_end_us),
                    exit_rtt_us: Some(exit_rtt_us),
                    ..Measurement::default()
                }
            }
            Some(Header::Download(total)) if total == reply.written => Measurement {
                bytes: Some(total),
                elapsed_us: reply.body_start.map(|start| micros(start).max(1)),
                ..Measurement::default()
            },
            _ => Measurement::failure(Fault::Incomplete),
        }
    }

    async fn dispatch(
        &self,
        route: &[String],
        target: &str,
        mode: &str,
        output: &mut Reply<'_>,
    ) -> Result<(), Fault> {
        if !valid_route(route, &self.alias, target, mode) {
            return Err(Fault::BadRequest);
        }
        let _permit = self.active.try_acquire().map_err(|_| Fault::Busy)?;
        if mode == "download" {
            let mut last = self.last_download.lock().map_err(|_| Fault::Busy)?;
            if last.is_some_and(|at| at.elapsed() < Duration::from_secs(25)) {
                return Err(Fault::Busy);
            }
            *last = Some(Instant::now());
        }
        let Some(next) = route.get(1) else {
            return self.exit.run(target, mode, output).await.map_err(|_| {
                if output.header.is_some() {
                    Fault::Incomplete
                } else {
                    Fault::ExitFailed
                }
            });
        };
        let peer = self.peers.get(next).ok_or(Fault::RouteUnconfigured)?;
        let request = Request {
            source: self.alias.clone(),
            route: route[1..].to_vec(),
            target: target.to_owned(),
            mode: mode.to_owned(),
        };
        relay(peer, request, output).await
    }
}

fn micros(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

async fn connect(candidate: &Candidate) -> std::io::Result<TcpStream> {
    let socket = if candidate.address.is_ipv4() { TcpSocket::new_v4()? } else { TcpSocket::new_v6()? };
    socket.bind(SocketAddr::new(candidate.source, 0))?;
    let stream = socket.connect(candidate.address).await?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

async fn receive_challenge(stream: &mut TcpStream) -> std::result::Result<[u8; 32], Fault> {
    let mut challenge = [0; 32];
    timeout(CHALLENGE_TIMEOUT, stream.read_exact(&mut challenge))
        .await
        .map_err(|_| Fault::PeerUnreachable)?
        .map_err(|_| Fault::PeerUnreachable)?;
    Ok(challenge)
}

async fn send_request(
    stream: &mut TcpStream,
    key: &hmac::Key,
    challenge: [u8; 32],
    request: &Request,
) -> Result<hmac::Tag> {
    let body = serde_json::to_vec(request)?;
    ensure!(body.len() <= MAX_PACKET, "path request exceeds wire limit");
    let tag = AuthInput::new(1, &challenge, &[&body]).sign(key);
    let mut packet = Vec::with_capacity(2 + body.len() + 32);
    packet.extend_from_slice(&u16::try_from(body.len())?.to_be_bytes());
    packet.extend_from_slice(&body);
    packet.extend_from_slice(tag.as_ref());
    stream.write_all(&packet).await?;
    Ok(tag)
}

async fn relay(peer: &Peer, request: Request, output: &mut Reply<'_>) -> Result<(), Fault> {
    for candidate in &peer.candidates {
        let mut stream = match timeout(CONNECT_TIMEOUT, connect(candidate)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(_)) | Err(_) => continue,
        };
        // Try alternatives only while no authenticated request has been sent.
        let challenge = match receive_challenge(&mut stream).await {
            Ok(challenge) => challenge,
            Err(Fault::PeerUnreachable) => continue,
            Err(fault) => return Err(fault),
        };
        // Writing the authenticated request commits this edge. A failed or
        // partial write cannot safely be replayed over another candidate.
        let request_mac =
            send_request(&mut stream, &peer.key, challenge, &request).await.map_err(|_| Fault::PeerAuth)?;
        let mut packet = [0; 41];
        timeout(ROUND, stream.read_exact(&mut packet))
            .await
            .map_err(|_| Fault::Timeout)?
            .map_err(|_| Fault::PeerAuth)?;
        let (data, tag) = packet.split_at(9);
        let data: [u8; 9] = data.try_into().map_err(|_| Fault::PeerAuth)?;
        let tag: &[u8; 32] = tag.try_into().map_err(|_| Fault::PeerAuth)?;
        if !AuthInput::new(2, &challenge, &[request_mac.as_ref(), &data]).verifies(&peer.key, tag) {
            return Err(Fault::PeerAuth);
        }
        let result = match Header::parse(data) {
            Some(Header::Error(fault)) => Err(fault),
            Some(Header::Latency(rtt)) if request.mode == "latency" => {
                output.latency(rtt).await.map_err(|_| Fault::Incomplete)
            }
            Some(Header::Download(bytes)) if request.mode == "download" => {
                output.download(bytes).await.map_err(|_| Fault::Incomplete)?;
                let mut remaining = usize::try_from(bytes).map_err(|_| Fault::Incomplete)?;
                let mut buf = [0; SAMPLE_CHUNK];
                let mut sample = Sample::for_link(&peer.key, &challenge, request_mac.as_ref());
                while remaining > 0 {
                    let span = remaining.min(buf.len());
                    let count = stream.read(&mut buf[..span]).await.map_err(|_| Fault::Incomplete)?;
                    if count == 0 || buf[..count].iter().any(|&byte| byte != sample.next()) {
                        return Err(Fault::Incomplete);
                    }
                    output.forward_sample(&mut buf[..count]).await.map_err(|_| Fault::Incomplete)?;
                    remaining -= count;
                }
                Ok(())
            }
            _ => Err(Fault::PeerAuth),
        };
        return result;
    }
    Err(Fault::PeerUnreachable)
}

#[cfg(test)]
#[path = "path_probe_tests.rs"]
mod tests;
