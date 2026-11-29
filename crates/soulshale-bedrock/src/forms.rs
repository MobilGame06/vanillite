//! Bedrock forms (server menus): the seam for plugins. A [`Forms`] handle sends a [`Form`] to a
//! Bedrock player; the answer reaches the [`FormHandler`] set on the handle. There is no Java
//! counterpart, so forms only exist for Bedrock players.

use std::sync::{Arc, Mutex, RwLock};

use rustc_hash::FxHashMap;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// A button of a simple form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub text: String,
    /// Image URL or resource path (`textures/...`).
    pub image: Option<String>,
}

/// An element of a custom form.
#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    Label(String),
    Input {
        text: String,
        placeholder: String,
        default: String,
    },
    Toggle {
        text: String,
        default: bool,
    },
    Slider {
        text: String,
        min: f32,
        max: f32,
        step: f32,
        default: f32,
    },
    Dropdown {
        text: String,
        options: Vec<String>,
        default: usize,
    },
}

/// A form.
#[derive(Debug, Clone, PartialEq)]
pub enum Form {
    /// Text with two buttons.
    Modal {
        title: String,
        content: String,
        yes: String,
        no: String,
    },
    /// Text with a list of buttons.
    Simple {
        title: String,
        content: String,
        buttons: Vec<Button>,
    },
    /// Input elements.
    Custom {
        title: String,
        elements: Vec<Element>,
    },
}

impl Form {
    /// The form's JSON as the client expects it.
    pub fn to_json(&self) -> String {
        let v = match self {
            Form::Modal {
                title,
                content,
                yes,
                no,
            } => json!({"type": "modal", "title": title, "content": content,
                        "button1": yes, "button2": no}),
            Form::Simple {
                title,
                content,
                buttons,
            } => {
                let buttons: Vec<Value> = buttons
                    .iter()
                    .map(|b| match &b.image {
                        Some(img) => {
                            let kind = if img.starts_with("http") {
                                "url"
                            } else {
                                "path"
                            };
                            json!({"text": b.text, "image": {"type": kind, "data": img}})
                        }
                        None => json!({"text": b.text}),
                    })
                    .collect();
                json!({"type": "form", "title": title, "content": content, "buttons": buttons})
            }
            Form::Custom { title, elements } => {
                let content: Vec<Value> = elements
                    .iter()
                    .map(|e| match e {
                        Element::Label(t) => json!({"type": "label", "text": t}),
                        Element::Input {
                            text,
                            placeholder,
                            default,
                        } => json!({"type": "input", "text": text, "placeholder": placeholder,
                                    "default": default}),
                        Element::Toggle { text, default } => {
                            json!({"type": "toggle", "text": text, "default": default})
                        }
                        Element::Slider {
                            text,
                            min,
                            max,
                            step,
                            default,
                        } => json!({"type": "slider", "text": text, "min": min, "max": max,
                                    "step": step, "default": default}),
                        Element::Dropdown {
                            text,
                            options,
                            default,
                        } => json!({"type": "dropdown", "text": text, "options": options,
                                    "default": default}),
                    })
                    .collect();
                json!({"type": "custom_form", "title": title, "content": content})
            }
        };
        v.to_string()
    }
}

/// A player's answer to a form.
#[derive(Debug, Clone, PartialEq)]
pub enum FormResponse {
    /// Closed without an answer.
    Closed,
    /// Modal form: the first (`true`) or second button.
    Modal(bool),
    /// Simple form: index of the button.
    Simple(usize),
    /// Custom form: one value per element (labels give `null`).
    Custom(Vec<Value>),
}

impl FormResponse {
    /// Parses the client's response JSON for a form of `form`'s kind.
    pub fn parse(form: &Form, data: Option<&str>) -> Option<FormResponse> {
        let Some(data) = data else {
            return Some(FormResponse::Closed);
        };
        let v: Value = serde_json::from_str(data.trim()).ok()?;
        match form {
            Form::Modal { .. } => v.as_bool().map(FormResponse::Modal),
            Form::Simple { buttons, .. } => v
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .filter(|&i| i < buttons.len())
                .map(FormResponse::Simple),
            Form::Custom { elements, .. } => match v {
                Value::Array(values) if values.len() == elements.len() => {
                    Some(FormResponse::Custom(values))
                }
                Value::Null => Some(FormResponse::Closed),
                _ => None,
            },
        }
    }
}

/// Receives the answers to forms.
pub trait FormHandler: Send + Sync {
    /// `player` (Java UUID of the Bedrock player) answered form `id`.
    fn response(&self, player: u128, id: u32, response: FormResponse);

    /// `player` answered a form sent as JSON ([`Forms::send_json`]): `data` is the answer as
    /// JSON text, `None` when the player closed the form.
    fn raw_response(&self, _player: u128, _id: u32, _data: Option<&str>) {}
}

/// What the frontend knows about one of its players (from the login).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BedrockPlayer {
    /// Xbox user id (empty when not authenticated, offline mode only).
    pub xuid: String,
    /// Gamertag.
    pub gamertag: String,
    /// The player's Java name (with the name prefix).
    pub java_name: String,
    /// The game version, e.g. `1.26.60`.
    pub version: String,
    /// The language code, e.g. `en_US`.
    pub language: String,
    /// The client's `DeviceOS` number.
    pub device_os: i32,
    /// The client's `UIProfile` number (0 classic, 1 pocket).
    pub ui_profile: i32,
    /// The client's `CurrentInputMode` number (1 mouse, 2 touch, 3 controller, 4 VR).
    pub input_mode: i32,
    /// The device model, e.g. `iPhone14,2`.
    pub device_model: String,
}

impl BedrockPlayer {
    /// The facts as the JSON object of the plugin ABI's `bedrock_player`.
    pub fn to_json(&self) -> String {
        json!({
            "xuid": self.xuid, "username": self.gamertag, "javaName": self.java_name,
            "version": self.version, "language": self.language, "deviceOs": self.device_os,
            "uiProfile": self.ui_profile, "inputMode": self.input_mode,
            "deviceModel": self.device_model,
        })
        .to_string()
    }
}

/// A sent form waiting for its answer.
#[derive(Debug, Clone)]
pub(crate) enum Pending {
    /// Built from a [`Form`]: answers are parsed against it.
    Typed(Form),
    /// Sent as JSON: answers go out as JSON.
    Raw,
}

/// Forms of the frontend's players.
#[derive(Default)]
pub(crate) struct FormRegistry {
    /// Open sessions by Java UUID: where to send forms.
    pub sessions: Mutex<FxHashMap<u128, mpsc::Sender<crate::session::Event>>>,
    /// The players of the open sessions, by Java UUID.
    pub players: Mutex<FxHashMap<u128, Arc<BedrockPlayer>>>,
    /// Sent forms waiting for an answer, by player and id.
    pub pending: Mutex<FxHashMap<(u128, u32), Pending>>,
    pub handler: RwLock<Option<Arc<dyn FormHandler>>>,
    pub next_id: std::sync::atomic::AtomicU32,
}

impl std::fmt::Debug for FormRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FormRegistry").finish_non_exhaustive()
    }
}

/// Forms open per player at most.
const MAX_PENDING: usize = 16;

impl FormRegistry {
    /// Delivers an answer from a session.
    pub fn answer(&self, player: u128, id: u32, data: Option<&str>) {
        let form = self
            .pending
            .lock()
            .ok()
            .and_then(|mut p| p.remove(&(player, id)));
        let Some(form) = form else {
            return;
        };
        let handler = self.handler.read().ok().and_then(|h| h.clone());
        match form {
            Pending::Typed(form) => {
                let Some(response) = FormResponse::parse(&form, data) else {
                    return;
                };
                if let Some(h) = handler {
                    h.response(player, id, response);
                }
            }
            Pending::Raw => {
                // The answer goes out as JSON: only well-formed JSON, `null` means closed.
                let data = match data.map(|d| serde_json::from_str::<Value>(d.trim())) {
                    None | Some(Ok(Value::Null)) => None,
                    Some(Ok(_)) => data.map(str::trim),
                    Some(Err(_)) => return,
                };
                if let Some(h) = handler {
                    h.raw_response(player, id, data);
                }
            }
        }
    }

    /// Forgets a player's forms.
    pub fn leave(&self, player: u128) {
        if let Ok(mut s) = self.sessions.lock() {
            s.remove(&player);
        }
        if let Ok(mut p) = self.players.lock() {
            p.remove(&player);
        }
        if let Ok(mut p) = self.pending.lock() {
            p.retain(|(u, _), _| *u != player);
        }
    }
}

/// Handle to send forms to Bedrock players (cheap to clone).
#[derive(Clone)]
pub struct Forms(pub(crate) Arc<FormRegistry>);

impl std::fmt::Debug for Forms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forms").finish_non_exhaustive()
    }
}

impl Forms {
    /// Sets who receives the answers.
    pub fn set_handler(&self, handler: Arc<dyn FormHandler>) {
        if let Ok(mut h) = self.0.handler.write() {
            *h = Some(handler);
        }
    }

    /// Sends a form to a Bedrock player (by Java UUID). Returns the form id, or `None` when the
    /// player is not connected through this frontend or has too many open forms.
    pub fn send(&self, player: u128, form: Form) -> Option<u32> {
        let json = form.to_json();
        self.queue(player, Pending::Typed(form), json).ok()
    }

    /// Sends a form given as its JSON (`type` `form`, `modal` or `custom_form`) to a Bedrock
    /// player; the answer reaches [`FormHandler::raw_response`].
    pub fn send_json(&self, player: u128, json: &str) -> Result<u32, SendError> {
        if json.len() > MAX_FORM_JSON {
            return Err(SendError::Invalid);
        }
        let value: Value = serde_json::from_str(json).map_err(|_| SendError::Invalid)?;
        match value.get("type").and_then(Value::as_str) {
            Some("form" | "modal" | "custom_form") => {}
            _ => return Err(SendError::Invalid),
        }
        self.queue(player, Pending::Raw, value.to_string())
    }

    fn queue(&self, player: u128, form: Pending, json: String) -> Result<u32, SendError> {
        let tx = self
            .0
            .sessions
            .lock()
            .map_err(|_| SendError::NotFound)?
            .get(&player)
            .ok_or(SendError::NotFound)?
            .clone();
        let id = self
            .0
            .next_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        {
            let mut pending = self.0.pending.lock().map_err(|_| SendError::Full)?;
            if pending.keys().filter(|(u, _)| *u == player).count() >= MAX_PENDING {
                return Err(SendError::Full);
            }
            pending.insert((player, id), form);
        }
        if tx.try_send(crate::session::Event::Form(id, json)).is_err() {
            if let Ok(mut pending) = self.0.pending.lock() {
                pending.remove(&(player, id));
            }
            return Err(SendError::Full);
        }
        Ok(id)
    }

    /// What the frontend knows about a player connected through it (by Java UUID).
    pub fn player(&self, player: u128) -> Option<Arc<BedrockPlayer>> {
        self.0.players.lock().ok()?.get(&player).cloned()
    }
}

/// Why [`Forms::send_json`] sent nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// The player is not connected through this frontend.
    NotFound,
    /// Not a form's JSON.
    Invalid,
    /// The player has too many open forms.
    Full,
}

/// The longest form JSON [`Forms::send_json`] takes.
const MAX_FORM_JSON: usize = 1 << 18;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_and_responses() {
        let form = Form::Simple {
            title: "Menu".into(),
            content: "Pick".into(),
            buttons: vec![Button {
                text: "A".into(),
                image: None,
            }],
        };
        assert!(form.to_json().contains("\"type\":\"form\""));
        assert_eq!(
            FormResponse::parse(&form, Some("0\n")),
            Some(FormResponse::Simple(0))
        );
        assert_eq!(FormResponse::parse(&form, Some("3")), None);
        assert_eq!(FormResponse::parse(&form, None), Some(FormResponse::Closed));
    }
}
