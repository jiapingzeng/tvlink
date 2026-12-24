//! LG's webOS websocket API (SSAP).

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    sync::{Mutex, mpsc, oneshot},
    time::{Instant, sleep, timeout},
};
use tokio_rustls::rustls::{
    self,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

use crate::{
    config::Tv,
    settings::{SETTINGS, number, same},
    transport::{
        Capability, Error, Input, SettingValues, PowerState, Result, Transport, TvState,
        within,
    },
    wol,
};

const CONNECT: Duration = Duration::from_secs(3);
const REPLY: Duration = Duration::from_secs(4);
const PAIRING: Duration = Duration::from_secs(60);
const POWER_ON: Duration = Duration::from_secs(60);
const PING_EVERY: Duration = Duration::from_secs(5);
const PING_LOST: Duration = Duration::from_secs(16);

const LUNA_SETTINGS: &str = "luna://com.webos.settingsservice/setSystemSettings";
const HDMI_APP: &str = "com.webos.app.hdmi";

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
type Socket = WebSocketStream<Box<dyn Io>>;

/// TVs present a self-signed certificate for no particular name, so there is
/// nothing to verify it against. TLS here stops passive listeners only.
#[derive(Debug)]
struct AcceptAny(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AcceptAny {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn offline(e: impl std::fmt::Display) -> Error {
    Error::Offline(e.to_string())
}

async fn open(host: &str, port: Option<u16>, secure: bool) -> Result<Socket> {
    let port = port.unwrap_or(if secure { 3001 } else { 3000 });
    let connect = async {
        let tcp = TcpStream::connect((host, port)).await.map_err(offline)?;
        tcp.set_nodelay(true).ok();
        let io: Box<dyn Io> = if secure {
            // Deprecated for lacking post-quantum key exchange, which no TV offers;
            // the alternative needs a C toolchain with CMake.
            #[allow(deprecated)]
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider.clone())
                .with_safe_default_protocol_versions()
                .map_err(offline)?
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AcceptAny(provider)))
                .with_no_client_auth();
            let name = ServerName::try_from(host.to_owned()).map_err(offline)?;
            let tls = tokio_rustls::TlsConnector::from(Arc::new(config));
            Box::new(tls.connect(name, tcp).await.map_err(offline)?)
        } else {
            Box::new(tcp)
        };
        let url = format!("ws://{host}:{port}/");
        Ok(tokio_tungstenite::client_async(url, io).await.map_err(offline)?.0)
    };
    timeout(CONNECT, connect).await.unwrap_or_else(|_| Err(offline("connection timed out")))
}

/// webOS 26 rejects the signed manifest older clients copied from LG's own app;
/// an unsigned one asking for the same permissions works across versions.
fn registration(key: Option<&str>) -> String {
    let mut payload = json!({
        "forcePairing": false,
        "pairingType": "PROMPT",
        "manifest": {
            "manifestVersion": 1,
            "permissions": [
                "LAUNCH", "CONTROL_AUDIO", "CONTROL_DISPLAY", "CONTROL_INPUT_TV", "CONTROL_POWER",
                "CONTROL_TV_SCREEN", "READ_APP_STATUS", "READ_INPUT_DEVICE_LIST",
                "READ_NETWORK_STATE", "READ_RUNNING_APPS", "READ_POWER_STATE", "READ_SETTINGS",
                "WRITE_SETTINGS", "WRITE_NOTIFICATION_ALERT", "WRITE_NOTIFICATION_TOAST",
                "READ_INSTALLED_APPS", "READ_UPDATE_INFO"
            ]
        }
    });
    if let Some(key) = key {
        payload["client-key"] = key.into();
    }
    json!({"type": "register", "id": "register_0", "payload": payload}).to_string()
}

async fn next_json(ws: &mut Socket) -> Result<Value> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str(text.as_str()).map_err(offline);
            }
            Some(Ok(Message::Close(_))) | None => return Err(offline("the TV closed the connection")),
            Some(Ok(_)) => {}
            Some(Err(e)) => return Err(offline(e)),
        }
    }
}

/// Returns the client key. Without one to offer, the TV asks its viewer first.
async fn register(ws: &mut Socket, key: Option<&str>) -> Result<String> {
    ws.send(Message::text(registration(key))).await.map_err(offline)?;
    let limit = if key.is_some() { REPLY } else { PAIRING };
    within(limit, async {
        loop {
            let msg = next_json(ws).await?;
            match msg["type"].as_str() {
                Some("registered") => {
                    return msg["payload"]["client-key"]
                        .as_str()
                        .or(key)
                        .map(str::to_owned)
                        .ok_or_else(|| Error::Rejected("no pairing key in the reply".into()));
                }
                Some("error") => {
                    let text = msg["error"].as_str().unwrap_or("pairing was declined");
                    return Err(Error::Rejected(text.to_owned()));
                }
                // A prompt despite our key means the TV has forgotten us.
                Some("response") if key.is_some() => return Err(Error::NotPaired),
                _ => {}
            }
        }
    })
    .await
}

type Pending = Arc<StdMutex<HashMap<String, oneshot::Sender<Result<Value>>>>>;

/// One registered connection. Dropping it closes the socket.
struct Session {
    outgoing: mpsc::Sender<String>,
    pending: Pending,
    closed: Arc<AtomicBool>,
    next_id: AtomicU64,
    /// Which settings the TV lets us read, as far as we have asked.
    readable: StdMutex<HashMap<(&'static str, &'static str), bool>>,
}

impl Session {
    fn start(ws: Socket) -> Self {
        let (outgoing, rx) = mpsc::channel(32);
        let pending = Pending::default();
        let closed = Arc::new(AtomicBool::new(false));
        tokio::spawn({
            let (pending, closed) = (pending.clone(), closed.clone());
            async move {
                Self::run(ws, rx, &pending).await;
                closed.store(true, Ordering::SeqCst);
                // Dropping the senders wakes every waiting request.
                pending.lock().unwrap().clear();
            }
        });
        Self { outgoing, pending, closed, next_id: AtomicU64::new(0), readable: StdMutex::default() }
    }

    async fn run(mut ws: Socket, mut rx: mpsc::Receiver<String>, pending: &Pending) {
        let mut ping = tokio::time::interval(PING_EVERY);
        let mut heard = Instant::now();
        loop {
            tokio::select! {
                text = rx.recv() => {
                    let Some(text) = text else { break };
                    if ws.send(Message::text(text)).await.is_err() { return }
                }
                frame = ws.next() => {
                    heard = Instant::now();
                    match frame {
                        Some(Ok(Message::Text(text))) => Self::dispatch(text.as_str(), pending),
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                        Some(Ok(_)) => {}
                    }
                }
                _ = ping.tick() => {
                    // A TV that lost power never closes the connection.
                    if heard.elapsed() > PING_LOST { return }
                    if ws.send(Message::Ping(Default::default())).await.is_err() { return }
                }
            }
        }
        let _ = timeout(Duration::from_millis(500), ws.close(None)).await;
    }

    fn dispatch(text: &str, pending: &Pending) {
        let Ok(mut msg) = serde_json::from_str::<Value>(text) else { return };
        let Some(id) = msg["id"].as_str() else { return };
        let Some(waiter) = pending.lock().unwrap().remove(id) else { return };
        let payload = msg["payload"].take();
        let failed = msg["type"] == "error" || payload["returnValue"] == false;
        let _ = waiter.send(if failed {
            let text = msg["error"].as_str().or(payload["errorText"].as_str());
            Err(Error::Rejected(text.unwrap_or("unknown error").to_owned()))
        } else {
            Ok(payload)
        });
    }

    fn alive(&self) -> bool {
        !self.closed.load(Ordering::SeqCst)
    }

    async fn request(&self, uri: &str, payload: Value) -> Result<Value> {
        let id = format!("r{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id.clone(), tx);
        let text = json!({"type": "request", "id": id, "uri": format!("ssap://{uri}"), "payload": payload});
        let result = within(REPLY, async {
            self.outgoing.send(text.to_string()).await.map_err(|_| offline("connection closed"))?;
            rx.await.unwrap_or_else(|_| Err(offline("connection closed")))
        })
        .await;
        self.pending.lock().unwrap().remove(&id);
        result
    }

    /// Calls an internal ("luna") service that the public API does not expose.
    /// The TV runs an alert's `onclose` action itself, so open one and close it.
    /// Its result is not reported back.
    async fn luna(&self, uri: &str, params: Value) -> Result<()> {
        let action = json!({"uri": uri, "params": params});
        let alert = self
            .request(
                "system.notifications/createAlert",
                json!({
                    "message": " ",
                    "buttons": [{"label": "", "onClick": uri, "params": params}],
                    "onclose": action,
                    "onfail": action,
                }),
            )
            .await?;
        let id = alert["alertId"].as_str().ok_or_else(|| Error::Rejected("no alert id".into()))?;
        self.request("system.notifications/closeAlert", json!({"alertId": id})).await?;
        Ok(())
    }

    /// `(state, processing)` in the TV's words. Old models lack the service, but
    /// they also drop off the network when off, so being connected means on.
    async fn raw_power(&self) -> Result<(String, String)> {
        match self.request("com.webos.service.tvpower/power/getPowerState", json!({})).await {
            Ok(p) => Ok((
                p["state"].as_str().unwrap_or("Active").to_owned(),
                p["processing"].as_str().unwrap_or("").to_owned(),
            )),
            Err(Error::Rejected(_)) => Ok(("Active".into(), String::new())),
            Err(e) => Err(e),
        }
    }

    async fn foreground(&self) -> Result<Option<String>> {
        let info =
            self.request("com.webos.applicationManager/getForegroundAppInfo", json!({})).await?;
        Ok(info["appId"].as_str().filter(|a| !a.is_empty()).map(input_id))
    }

    /// Reads the catalogued settings of a category that the TV will tell us.
    ///
    /// One name it withholds fails a whole request, so after a refusal each is
    /// asked for alone, once. Answers are remembered as they come in, which
    /// lets the next read carry on where one that ran out of time stopped.
    async fn read_settings(&self, category: &'static str) -> SettingValues {
        let keys: Vec<_> = {
            let readable = self.readable.lock().unwrap();
            let all = SETTINGS.iter().filter(|s| s.category == category).map(|s| s.key);
            all.filter(|k| readable.get(&(category, *k)) != Some(&false)).collect()
        };
        if keys.is_empty() {
            return SettingValues::new();
        }
        let read = async |keys: &[&'static str]| {
            let request = json!({"category": category, "keys": keys});
            let mut reply = self.request("settings/getSystemSettings", request).await?;
            Ok::<_, Error>(match reply["settings"].take() {
                Value::Object(values) => values.into_iter().collect::<SettingValues>(),
                _ => SettingValues::new(),
            })
        };
        match read(&keys).await {
            Ok(values) => return values,
            Err(Error::Rejected(_)) => {}
            Err(_) => return SettingValues::new(),
        }
        let each = keys.iter().map(async |key| {
            let result = read(&[*key]).await;
            if matches!(result, Ok(_) | Err(Error::Rejected(_))) {
                self.readable.lock().unwrap().insert((category, *key), result.is_ok());
            }
            result.unwrap_or_default()
        });
        futures_util::future::join_all(each).await.into_iter().flatten().collect()
    }
}


/// `com.webos.app.hdmi2` is the app that shows input `HDMI_2`.
fn input_id(app: &str) -> String {
    match app.strip_prefix(HDMI_APP) {
        Some(n) if !n.is_empty() => format!("HDMI_{n}"),
        _ => app.to_owned(),
    }
}

fn byte(v: &Value) -> Option<u8> {
    number(v).and_then(|n| u8::try_from(n).ok())
}

fn classify(state: &str) -> PowerState {
    match state {
        "Screen Off" => PowerState::ScreenOff,
        "Active Standby" | "Suspend" | "Power Off" => PowerState::Standby,
        _ => PowerState::On,
    }
}

pub struct WebOsTransport {
    tv: Tv,
    session: Mutex<Option<Arc<Session>>>,
    /// Set when the TV rejects our key. Reconnecting would put a pairing prompt
    /// on screen every few seconds, so nothing is tried until the user re-pairs.
    forgotten: AtomicBool,
}

impl WebOsTransport {
    pub fn new(tv: Tv) -> Self {
        Self { tv, session: Mutex::new(None), forgotten: AtomicBool::new(false) }
    }

    async fn session(&self) -> Result<Arc<Session>> {
        let mut slot = self.session.lock().await;
        if let Some(session) = slot.as_ref().filter(|s| s.alive()) {
            return Ok(session.clone());
        }
        *slot = None;
        let key = self.tv.client_key.as_deref().ok_or(Error::NotPaired)?;
        if self.forgotten.load(Ordering::SeqCst) {
            return Err(Error::NotPaired);
        }
        let mut ws = open(&self.tv.host, self.tv.port, self.tv.secure).await?;
        if let Err(e) = register(&mut ws, Some(key)).await {
            if matches!(e, Error::NotPaired) {
                self.forgotten.store(true, Ordering::SeqCst);
            }
            return Err(e);
        }
        let session = Arc::new(Session::start(ws));
        *slot = Some(session.clone());
        Ok(session)
    }

    async fn wake_until_on(&self) -> Result<()> {
        let mut toggled: Option<Instant> = None;
        loop {
            let attempt = async {
                let session = self.session().await?;
                let (state, processing) = session.raw_power().await?;
                match classify(&state) {
                    PowerState::On if processing.is_empty() => return Ok(true),
                    PowerState::ScreenOff => {
                        session.request("com.webos.service.tvpower/power/turnOnScreen", json!({})).await?;
                        return Ok(true);
                    }
                    // In networked standby `turnOff` acts as a toggle. Leave time
                    // for it to work, since a second one would turn the TV off.
                    PowerState::Standby
                        if processing.is_empty()
                            && toggled.is_none_or(|t| t.elapsed() > Duration::from_secs(8)) =>
                    {
                        toggled = Some(Instant::now());
                        session.request("system/turnOff", json!({})).await?;
                    }
                    _ => {}
                }
                Ok(false)
            };
            match attempt.await {
                Ok(true) => return Ok(()),
                Err(Error::NotPaired) => return Err(Error::NotPaired),
                Ok(false) | Err(_) => sleep(Duration::from_millis(500)).await,
            }
        }
    }
}

#[async_trait]
impl Transport for WebOsTransport {
    fn name(&self) -> &'static str {
        "webOS"
    }

    fn supports(&self, _: Capability) -> bool {
        true
    }

    async fn power_on(&self) -> Result<()> {
        let macs: Vec<_> = self.tv.macs.iter().filter_map(|m| wol::parse_mac(m)).collect();
        let ip = self.tv.host.parse::<Ipv4Addr>().ok();
        let wake = async {
            // A development TV on this machine; keep its packets off the network.
            if ip.is_some_and(|ip| ip.is_loopback()) {
                std::future::pending::<()>().await;
            }
            loop {
                if let Err(error) = wol::send(&macs, ip) {
                    // Normal for the first seconds after boot or resume.
                    tracing::debug!(%error, "wake packet not sent");
                }
                sleep(Duration::from_secs(1)).await;
            }
        };
        tokio::select! {
            result = within(POWER_ON, self.wake_until_on()) => result,
            () = wake => unreachable!("the wake loop never ends"),
        }
    }

    async fn power_off(&self, only_if_input: Option<&str>) -> Result<bool> {
        let session = self.session().await?;
        let (state, processing) = session.raw_power().await?;
        if classify(&state) == PowerState::Standby || processing.contains("Power Off") {
            // `turnOff` would toggle it back on.
            return Ok(true);
        }
        if let Some(wanted) = only_if_input {
            let current = session.foreground().await?;
            if current.as_deref() != Some(wanted) {
                tracing::info!(?current, wanted, "TV is showing something else, leaving it on");
                return Ok(false);
            }
        }
        match session.request("system/turnOff", json!({})).await {
            // It often powers down without answering.
            Ok(_) | Err(Error::Timeout | Error::Offline(_)) => Ok(true),
            Err(e) => Err(e),
        }
    }

    async fn set_screen(&self, on: bool) -> Result<()> {
        let session = self.session().await?;
        let verb = if on { "turnOnScreen" } else { "turnOffScreen" };
        let uri = format!("com.webos.service.tvpower/power/{verb}");
        session.request(&uri, json!({"standbyMode": "active"})).await?;
        Ok(())
    }

    async fn set_input(&self, id: &str) -> Result<()> {
        let session = self.session().await?;
        if id.starts_with("com.") || !id.contains('_') {
            // An app; only happens when undoing a switch away from one.
            session.request("system.launcher/launch", json!({"id": id})).await?;
        } else {
            session.request("tv/switchInput", json!({"inputId": id})).await?;
        }
        Ok(())
    }

    async fn set_volume(&self, volume: u8) -> Result<()> {
        self.session().await?.request("audio/setVolume", json!({"volume": volume.min(100)})).await?;
        Ok(())
    }

    async fn set_mute(&self, mute: bool) -> Result<()> {
        self.session().await?.request("audio/setMute", json!({"mute": mute})).await?;
        Ok(())
    }

    async fn set_settings(&self, category: &str, values: &SettingValues) -> Result<()> {
        let session = self.session().await?;
        let change = json!({"category": category, "settings": values});
        if let Err(Error::Rejected(error)) = session.luna(LUNA_SETTINGS, change.clone()).await {
            // Models from 2024 on also have a public way in.
            tracing::debug!(error, "alert route refused, trying the public one");
            session.request("settings/setSystemSettings", change).await?;
        }
        // The call above cannot report failure, so read the settings back.
        let keys: Vec<_> = values.keys().collect();
        for _ in 0..6 {
            sleep(Duration::from_millis(150)).await;
            let read = session
                .request("settings/getSystemSettings", json!({"category": category, "keys": keys}))
                .await;
            match read {
                Ok(p) if values.iter().all(|(k, v)| {
                    let now = &p["settings"][k];
                    now.is_null() || same(now, v)
                }) =>
                {
                    return Ok(());
                }
                Ok(_) => {}
                Err(Error::Rejected(error)) => {
                    tracing::debug!(error, "cannot read the setting back, assuming it worked");
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
        }
        Err(Error::Rejected("the setting did not change".into()))
    }

    async fn get_setting(&self, category: &str, key: &str) -> Result<Option<Value>> {
        let request = json!({"category": category, "keys": [key]});
        match self.session().await?.request("settings/getSystemSettings", request).await {
            Ok(mut p) => Ok(Some(p["settings"][key].take()).filter(|v| !v.is_null())),
            Err(Error::Rejected(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn state(&self) -> Result<TvState> {
        let session = self.session().await?;
        let (state, _) = session.raw_power().await?;
        let power = classify(&state);
        if power == PowerState::Standby {
            return Ok(TvState { power, ..TvState::default() });
        }
        let (input, inputs, volume, picture, other) = tokio::join!(
            session.foreground(),
            session.request("tv/getExternalInputList", json!({})),
            session.request("audio/getVolume", json!({})),
            session.read_settings("picture"),
            session.read_settings("other"),
        );
        // Each is optional: a model without one of these is still usable.
        let volume = volume.unwrap_or_default();
        let status = if volume["volumeStatus"].is_object() { &volume["volumeStatus"] } else { &volume };
        Ok(TvState {
            power,
            input: input.ok().flatten(),
            inputs: inputs.map(|l| parse_inputs(&l)).unwrap_or_default(),
            volume: byte(&status["volume"]),
            muted: status["muteStatus"].as_bool().or(status["muted"].as_bool()),
            settings: [("picture", picture), ("other", other)]
                .into_iter()
                .map(|(category, values)| (category.to_owned(), values))
                .collect(),
        })
    }

    async fn keep_alive(&self) -> Result<()> {
        self.session().await.map(drop)
    }

    async fn reset(&self) {
        *self.session.lock().await = None;
    }
}

fn parse_inputs(list: &Value) -> Vec<Input> {
    let devices = list["devices"].as_array().map(Vec::as_slice).unwrap_or_default();
    devices
        .iter()
        .filter_map(|d| {
            let id = d["id"].as_str()?;
            Some(Input {
                id: id.to_owned(),
                label: d["label"].as_str().unwrap_or(id).to_owned(),
                connected: d["connected"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

/// Pairs with a TV, which shows a prompt that someone must accept on its remote.
pub async fn pair(host: &str, port: Option<u16>) -> Result<Tv> {
    // TLS first: newer firmware refuses plain connections, the oldest lacks TLS.
    let (mut ws, secure) = match open(host, port, true).await {
        Ok(ws) => (ws, true),
        Err(tls) => match open(host, port, false).await {
            Ok(ws) => (ws, false),
            Err(_) => return Err(tls),
        },
    };
    let key = register(&mut ws, None).await?;
    let session = Session::start(ws);

    // Best effort: without this the TV may ignore wake packets.
    let wol = json!({"category": "network", "settings": {"wolwowlOnOff": "true"}});
    if let Err(error) = session.luna(LUNA_SETTINGS, wol).await {
        tracing::warn!(%error, "could not switch on Wake-on-LAN in the TV's settings");
    }

    let (network, software, system) = tokio::join!(
        session.request("com.webos.service.connectionmanager/getinfo", json!({})),
        session.request("com.webos.service.update/getCurrentSWInformation", json!({})),
        session.request("system/getSystemInfo", json!({})),
    );
    let (network, software, system) =
        (network.unwrap_or_default(), software.unwrap_or_default(), system.unwrap_or_default());
    let mut macs = Vec::new();
    for mac in [
        &network["wiredInfo"]["macAddress"],
        &network["wifiInfo"]["macAddress"],
        &software["device_id"],
    ] {
        let Some(mac) = mac.as_str().filter(|m| wol::parse_mac(m).is_some()) else { continue };
        let mac = mac.to_ascii_lowercase();
        if !macs.contains(&mac) {
            macs.push(mac);
        }
    }
    let name = system["modelName"].as_str().map_or_else(|| "LG TV".into(), |m| format!("LG {m}"));
    Ok(Tv { name, host: host.to_owned(), macs, client_key: Some(key), secure, port })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_come_as_either_type() {
        assert_eq!(byte(&json!("80")), Some(80));
        assert_eq!(byte(&json!(80)), Some(80));
        assert_eq!(byte(&json!("off")), None);
        assert_eq!(byte(&json!(300)), None);
        assert!(same(&json!("-5"), &json!(-5)));
        assert!(!same(&json!("cinema"), &json!("game")));
    }

    #[test]
    fn hdmi_apps_map_to_inputs() {
        assert_eq!(input_id("com.webos.app.hdmi3"), "HDMI_3");
        assert_eq!(input_id("netflix"), "netflix");
    }
}
