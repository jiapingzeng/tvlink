//! A webOS TV that exists only in memory, for tests and for trying the window
//! without a real TV. Speaks plain websocket on a random or chosen port.

use std::{collections::HashMap, net::SocketAddr, sync::{Arc, Mutex}, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

pub const KEY: &str = "fake-client-key";

#[derive(Debug, Clone)]
pub struct Tv {
    pub power: String,
    pub app: String,
    pub volume: u64,
    pub muted: bool,
    pub picture: serde_json::Map<String, Value>,
    pub network: serde_json::Map<String, Value>,
    pub other: serde_json::Map<String, Value>,
    /// Settings the TV refuses to report, failing the whole request.
    pub withheld: Vec<&'static str>,
    /// Forget pairings, as after a factory reset.
    pub forgetful: bool,
    pub decline: bool,
    /// Accept settings but do not apply them.
    pub stubborn: bool,
    pub registrations: u32,
    /// Every request URI received.
    pub log: Vec<String>,
}

impl Default for Tv {
    fn default() -> Self {
        let picture = json!({"backlight": "50", "contrast": 85, "brightness": 50, "color": "55", "pictureMode": "expert1", "sharpness": "10", "colorTemperature": "-50", "hdrDynamicToneMapping": "on", "peakBrightness": "off", "gamma": "medium", "motionProOLED": "off", "energySaving": "off"});
        let other = json!({"gameGenre": "Standard", "gameOptimization": "on", "freesync": "off", "inputOptimization": "auto", "blackStabilizer": 13, "whiteStabilizer": 13, "lowLevelAdjustment": 0, "blueLight": "off", "fpsCounter": "off", "crosshair": "off", "gameScreenSize": "full", "gameScreenRatio": "16:9", "gameScreenPosition": "middle"});
        Self {
            power: "Active".into(),
            app: "com.webos.app.hdmi1".into(),
            volume: 12,
            muted: false,
            picture: picture.as_object().unwrap().clone(),
            network: Default::default(),
            other: other.as_object().unwrap().clone(),
            withheld: Vec::new(),
            forgetful: false,
            decline: false,
            stubborn: false,
            registrations: 0,
            log: Vec::new(),
        }
    }
}

pub type Shared = Arc<Mutex<Tv>>;

pub async fn start(addr: &str, tv: Tv) -> (SocketAddr, Shared) {
    let listener = TcpListener::bind(addr).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let tv = Arc::new(Mutex::new(tv));
    let shared = tv.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(client(stream, shared.clone()));
        }
    });
    (addr, tv)
}

async fn client(stream: tokio::net::TcpStream, tv: Shared) {
    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else { return };
    let mut alerts: HashMap<String, Value> = HashMap::new();
    while let Some(Ok(frame)) = ws.next().await {
        let Message::Text(text) = frame else { continue };
        let msg: Value = serde_json::from_str(text.as_str()).unwrap();
        let mut replies = Vec::new();
        if msg["type"] == "register" {
            let (forgetful, decline) = {
                let mut tv = tv.lock().unwrap();
                tv.registrations += 1;
                (tv.forgetful, tv.decline)
            };
            let known = msg["payload"]["client-key"] == KEY && !forgetful;
            if !known {
                replies.push(json!({"type": "response", "id": "register_0", "payload": {"pairingType": "PROMPT", "returnValue": true}}));
            }
            if known || (!decline && msg["payload"]["client-key"].is_null()) {
                replies.push(json!({"type": "registered", "id": "register_0", "payload": {"client-key": KEY}}));
            } else if decline {
                replies.push(json!({"type": "error", "id": "register_0", "error": "403 User denied access"}));
            }
        } else {
            let uri = msg["uri"].as_str().unwrap().trim_start_matches("ssap://").to_owned();
            let reply = respond(&mut tv.lock().unwrap(), &mut alerts, &uri, &msg["payload"]);
            replies.push(match reply {
                Some(mut payload) => {
                    payload["returnValue"] = true.into();
                    json!({"type": "response", "id": msg["id"], "payload": payload})
                }
                None => json!({"type": "error", "id": msg["id"], "error": "404 no such service or method", "payload": {}}),
            });
        }
        for reply in replies {
            // A person takes a moment to find the remote.
            if reply["type"] == "registered" && msg["payload"]["client-key"].is_null() {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            if ws.send(Message::text(reply.to_string())).await.is_err() {
                return;
            }
        }
    }
}

fn respond(tv: &mut Tv, alerts: &mut HashMap<String, Value>, uri: &str, p: &Value) -> Option<Value> {
    tv.log.push(uri.to_owned());
    Some(match uri {
        "com.webos.service.tvpower/power/getPowerState" => json!({"state": tv.power}),
        "com.webos.service.tvpower/power/turnOffScreen" => {
            tv.power = "Screen Off".into();
            json!({})
        }
        "com.webos.service.tvpower/power/turnOnScreen" => {
            tv.power = "Active".into();
            json!({})
        }
        "system/turnOff" => {
            // A toggle, like the real thing in networked standby.
            tv.power = match tv.power.as_str() {
                "Active Standby" => "Active",
                "Suspend" => "Suspend", // stands for a TV that never comes on
                _ => "Active Standby",
            }
            .into();
            json!({})
        }
        "com.webos.applicationManager/getForegroundAppInfo" => json!({"appId": tv.app}),
        "tv/getExternalInputList" => json!({"devices": [
            {"id": "HDMI_1", "label": "PC", "connected": true},
            {"id": "HDMI_2", "label": "PlayStation 5", "connected": true},
            {"id": "HDMI_3", "label": "HDMI 3", "connected": false}]}),
        "tv/switchInput" => {
            let n = p["inputId"].as_str()?.strip_prefix("HDMI_")?;
            tv.app = format!("com.webos.app.hdmi{n}");
            json!({})
        }
        "audio/getVolume" => json!({"volumeStatus": {"volume": tv.volume, "muteStatus": tv.muted}}),
        "audio/setVolume" => {
            tv.volume = p["volume"].as_u64()?;
            json!({})
        }
        "audio/setMute" => {
            tv.muted = p["mute"].as_bool()?;
            json!({})
        }
        "settings/getSystemSettings" => {
            let wanted = p["keys"].as_array()?;
            if wanted.iter().any(|k| tv.withheld.contains(&k.as_str().unwrap_or_default())) {
                return None;
            }
            let source = match p["category"].as_str()? {
                "network" => &tv.network,
                "other" => &tv.other,
                _ => &tv.picture,
            };
            let settings: serde_json::Map<_, _> = wanted
                .iter()
                .filter_map(|k| k.as_str())
                .filter_map(|k| Some((k.to_owned(), source.get(k)?.clone())))
                .collect();
            json!({"settings": settings})
        }
        "system.notifications/createAlert" => {
            let id = format!("alert-{}", alerts.len());
            alerts.insert(id.clone(), p["onclose"].clone());
            json!({"alertId": id})
        }
        "system.notifications/closeAlert" => {
            let action = alerts.remove(p["alertId"].as_str()?)?;
            assert_eq!(action["uri"], "luna://com.webos.settingsservice/setSystemSettings");
            let values = action["params"]["settings"].as_object()?.clone();
            if !tv.stubborn {
                match action["params"]["category"].as_str()? {
                    "picture" => tv.picture.extend(values),
                    "network" => tv.network.extend(values),
                    "other" => tv.other.extend(values),
                    other => panic!("unexpected category {other}"),
                }
            }
            json!({})
        }
        "com.webos.service.connectionmanager/getinfo" => json!({
            "wiredInfo": {"macAddress": "A8:23:FE:00:00:01"}, "wifiInfo": {"macAddress": "a8:23:fe:00:00:02"}}),
        "com.webos.service.update/getCurrentSWInformation" => json!({"device_id": "a8:23:fe:00:00:01"}),
        "system/getSystemInfo" => json!({"modelName": "OLED42C2PUA"}),
        _ => return None,
    })
}
