//! Google OAuth2 (installed-app flow) and the few REST calls the scheduler needs.

use std::cell::RefCell;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::logger::Logger;

pub const SCOPES: [&str; 5] = [
    "https://www.googleapis.com/auth/gmail.readonly",
    "https://www.googleapis.com/auth/gmail.send",
    "https://www.googleapis.com/auth/gmail.compose",
    "https://www.googleapis.com/auth/calendar.readonly",
    "https://www.googleapis.com/auth/calendar.events",
];

/// Tokens count as expired this long before their real expiry (as google-auth does).
const EXPIRY_SKEW_SECS: i64 = 225;

#[derive(Clone)]
pub struct ApiBase {
    pub calendar: String,
    pub gmail: String,
}

impl Default for ApiBase {
    fn default() -> Self {
        ApiBase {
            calendar: "https://www.googleapis.com/calendar/v3".into(),
            gmail: "https://gmail.googleapis.com/gmail/v1".into(),
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .build()
        .into()
}

fn read_json(
    result: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<(u16, Value), String> {
    let mut response = result.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    match serde_json::from_str(&body) {
        Ok(value) => Ok((status, value)),
        Err(_) if status >= 300 => Ok((status, Value::String(body))),
        Err(e) => Err(format!("invalid JSON response (HTTP {status}): {e}")),
    }
}

fn str_field(value: &Value, key: &str) -> Result<String, String> {
    value[key]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("missing field '{key}'"))
}

#[derive(Clone)]
pub struct Token {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub token_uri: String,
    pub client_id: String,
    pub client_secret: String,
    pub expiry: Option<DateTime<Utc>>,
}

impl Token {
    pub fn expired(&self) -> bool {
        self.expiry
            .is_some_and(|e| Utc::now() >= e - chrono::Duration::seconds(EXPIRY_SKEW_SECS))
    }

    pub fn valid(&self) -> bool {
        !self.access_token.is_empty() && !self.expired()
    }

    pub fn load(path: &Path) -> Result<Token, String> {
        let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
        let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        let expiry = match v["expiry"].as_str() {
            Some(s) => Some(
                DateTime::parse_from_rfc3339(s)
                    .map_err(|e| format!("bad expiry: {e}"))?
                    .with_timezone(&Utc),
            ),
            None => None,
        };
        Ok(Token {
            access_token: str_field(&v, "token")?,
            refresh_token: v["refresh_token"].as_str().map(str::to_string),
            token_uri: str_field(&v, "token_uri")?,
            client_id: str_field(&v, "client_id")?,
            client_secret: str_field(&v, "client_secret")?,
            expiry,
        })
    }

    /// Write the token, readable by the owner only.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let v = json!({
            "token": self.access_token,
            "refresh_token": self.refresh_token,
            "token_uri": self.token_uri,
            "client_id": self.client_id,
            "client_secret": self.client_secret,
            "scopes": SCOPES,
            "expiry": self.expiry.map(|e| e.to_rfc3339()),
        });
        let write = || -> std::io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(path)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
            file.write_all(v.to_string().as_bytes())
        };
        write().map_err(|e| format!("cannot save token: {e}"))
    }

    /// Apply a token endpoint response.
    fn update(&mut self, response: &Value) -> Result<(), String> {
        self.access_token = str_field(response, "access_token")?;
        if let Some(refresh) = response["refresh_token"].as_str() {
            self.refresh_token = Some(refresh.to_string());
        }
        self.expiry = response["expires_in"]
            .as_i64()
            .map(|s| Utc::now() + chrono::Duration::seconds(s));
        Ok(())
    }

    pub fn refresh(&mut self) -> Result<(), String> {
        let refresh_token = self.refresh_token.clone().ok_or("no refresh token")?;
        let scope = SCOPES.join(" ");
        let response = token_request(
            &self.token_uri,
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", &refresh_token),
                ("client_id", &self.client_id),
                ("client_secret", &self.client_secret),
                ("scope", &scope),
            ],
        )?;
        self.update(&response)
    }
}

fn token_request(uri: &str, form: &[(&str, &str)]) -> Result<Value, String> {
    let (status, body) = read_json(agent().post(uri).send_form(form.iter().copied()))?;
    if status >= 300 {
        return Err(format!("token endpoint returned HTTP {status}: {body}"));
    }
    Ok(body)
}

pub struct GoogleAuth {
    credentials_file: PathBuf,
    token_file: PathBuf,
    logger: Logger,
}

impl GoogleAuth {
    pub fn new(home: &Path, credentials_file: PathBuf) -> Result<Self, String> {
        let secure_dir = home.join(".viber_scheduler").join("auth");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&secure_dir)
            .map_err(|e| format!("cannot create {}: {e}", secure_dir.display()))?;
        let logger = Logger::new("google_auth", None);
        logger.info("Google API Auth initialized with secure storage");
        Ok(GoogleAuth {
            credentials_file,
            token_file: secure_dir.join("token.json"),
            logger,
        })
    }

    /// Usable credentials, or `None` when a new sign-in is needed but there is no
    /// client secrets file. `open_browser` receives the consent URL.
    pub fn authenticate(&self, open_browser: &dyn Fn(&str)) -> Result<Option<Token>, String> {
        self.try_authenticate(open_browser).inspect_err(|e| {
            self.logger.error(&format!("Authentication failed: {e}"));
        })
    }

    fn try_authenticate(&self, open_browser: &dyn Fn(&str)) -> Result<Option<Token>, String> {
        let mut existing = None;
        if self.token_file.exists() {
            self.logger
                .info("Loading existing credentials from secure storage");
            existing = Some(Token::load(&self.token_file)?);
        }
        let token = match existing {
            Some(token) if token.valid() => return Ok(Some(token)),
            Some(mut token) if token.expired() && token.refresh_token.is_some() => {
                self.logger.info("Refreshing expired credentials...");
                token.refresh()?;
                token
            }
            _ => {
                if !self.credentials_file.exists() {
                    let file = self.credentials_file.display();
                    self.logger
                        .error(&format!("Credentials file not found: {file}"));
                    println!("❌ Error: {file} not found!");
                    println!(
                        "Please download your OAuth2 credentials JSON file from Google Cloud Console"
                    );
                    println!("and save it as 'credentials.json' in the current directory.");
                    return Ok(None);
                }
                self.logger.info("Starting OAuth2 authentication...");
                println!("🔐 Starting OAuth2 authentication...");
                println!("Your browser will open for Google authentication.");
                run_local_server(&self.credentials_file, open_browser)?
            }
        };
        token.save(&self.token_file)?;
        self.logger.info(&format!(
            "Credentials saved securely to {}",
            self.token_file.display()
        ));
        println!("✅ Authentication successful!");
        Ok(Some(token))
    }
}

fn random_string() -> Result<String, String> {
    let mut bytes = [0u8; 48];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Authorization-code flow with PKCE and a one-shot localhost redirect server.
fn run_local_server(credentials: &Path, open_browser: &dyn Fn(&str)) -> Result<Token, String> {
    let text = fs::read_to_string(credentials).map_err(|e| e.to_string())?;
    let file: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let config = ["web", "installed"]
        .iter()
        .find_map(|k| file.get(k))
        .ok_or("Client secrets must be for a web or installed app.")?;

    let listener = TcpListener::bind(("localhost", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect_uri = format!("http://localhost:{port}/");
    let state = random_string()?;
    let verifier = random_string()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));

    let mut token = Token {
        access_token: String::new(),
        refresh_token: None,
        token_uri: str_field(config, "token_uri")?,
        client_id: str_field(config, "client_id")?,
        client_secret: str_field(config, "client_secret")?,
        expiry: None,
    };
    let mut url = Url::parse(&str_field(config, "auth_uri")?).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &token.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", &SCOPES.join(" "))
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("access_type", "offline");
    println!("Please visit this URL to authorize this application: {url}");
    open_browser(url.as_str());

    let code = wait_for_code(&listener, &state)?;
    let response = token_request(
        &token.token_uri,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("client_id", &token.client_id),
            ("client_secret", &token.client_secret),
            ("redirect_uri", &redirect_uri),
            ("code_verifier", &verifier),
        ],
    )?;
    token.update(&response)?;
    Ok(token)
}

fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, String> {
    loop {
        let (stream, _) = listener.accept().map_err(|e| e.to_string())?;
        // Browsers may open idle preconnect sockets; skip anything without a callback.
        let Some(params) = read_callback(&stream) else {
            continue;
        };
        let get = |key: &str| params.iter().find(|(k, _)| k == key).map(|(_, v)| v);
        if let Some(error) = get("error") {
            return Err(format!("authorization failed: {error}"));
        }
        let Some(code) = get("code") else { continue };
        if get("state").map(String::as_str) != Some(state) {
            return Err("authorization failed: state mismatch".into());
        }
        return Ok(code.clone());
    }
}

fn read_callback(mut stream: &TcpStream) -> Option<Vec<(String, String)>> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let mut header = String::new();
    while reader.read_line(&mut header).ok()? > 2 {
        header.clear();
    }
    let body = "The authentication flow has completed. You may close this window.";
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let path = request_line.split_whitespace().nth(1)?;
    let url = Url::parse("http://localhost").ok()?.join(path).ok()?;
    Some(url.query_pairs().into_owned().collect())
}

/// Authenticated API client; refreshes the token when it expires or is rejected.
pub struct Client {
    base: ApiBase,
    token: RefCell<Token>,
    agent: ureq::Agent,
}

impl Client {
    pub fn new(base: ApiBase, token: Token) -> Self {
        Client {
            base,
            token: RefCell::new(token),
            agent: agent(),
        }
    }

    fn request(
        &self,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value, String> {
        let mut retried = false;
        loop {
            let mut token = self.token.borrow_mut();
            if token.expired() && token.refresh_token.is_some() {
                token.refresh()?;
            }
            let auth = format!("Bearer {}", token.access_token);
            let result = match body {
                Some(body) => self
                    .agent
                    .post(url)
                    .header("Authorization", &auth)
                    .header("Content-Type", "application/json")
                    .query_pairs(query.iter().copied())
                    .send(body.to_string()),
                None => self
                    .agent
                    .get(url)
                    .header("Authorization", &auth)
                    .query_pairs(query.iter().copied())
                    .call(),
            };
            let (status, value) = read_json(result)?;
            if status == 401 && !retried && token.refresh_token.is_some() {
                token.refresh()?;
                retried = true;
                continue;
            }
            if status >= 300 {
                return Err(format!("HTTP {status} from {url}: {value}"));
            }
            return Ok(value);
        }
    }

    pub fn list_events(&self, time_min: &str, time_max: &str) -> Result<Value, String> {
        self.request(
            &format!("{}/calendars/primary/events", self.base.calendar),
            &[
                ("timeMin", time_min),
                ("timeMax", time_max),
                ("singleEvents", "true"),
                ("orderBy", "startTime"),
            ],
            None,
        )
    }

    pub fn insert_event(&self, event: &Value) -> Result<Value, String> {
        let url = format!("{}/calendars/primary/events", self.base.calendar);
        self.request(&url, &[], Some(event))
    }

    pub fn calendar_list(&self) -> Result<Value, String> {
        let url = format!("{}/users/me/calendarList", self.base.calendar);
        self.request(&url, &[], None)
    }

    pub fn gmail_profile(&self) -> Result<Value, String> {
        let url = format!("{}/users/me/profile", self.base.gmail);
        self.request(&url, &[], None)
    }
}
