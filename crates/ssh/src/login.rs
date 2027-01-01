//! Making a connection: the key of the server, then the keys or the password of
//! the user.

use crate::{runtime, Live, Login, Problem, Server, TIMEOUT};
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::AgentClient;
use russh::keys::agent::AgentIdentity;
use russh::keys::known_hosts::{check_known_hosts_path, known_host_keys_path, learn_known_hosts_path};
use russh::keys::{load_secret_key, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{MethodKind, MethodSet};
use russh_sftp::client::SftpSession;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The directory of the keys and of the known hosts, shared with the programs of
/// OpenSSH.
fn ssh_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join(".ssh")
}

pub(crate) struct Client {
    host: String,
    port: u16,
    trust: Option<String>,
    problem: Arc<Mutex<Option<Problem>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, shown: &PublicKeyOrCertificate) -> Result<bool, russh::Error> {
        let key = shown.public_key();
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let file = ssh_dir().join("known_hosts");
        let problem = match check_known_hosts_path(&self.host, self.port, &key, &file) {
            Ok(true) => return Ok(true),
            Ok(false) if self.trust.as_deref() == Some(&fingerprint) => {
                // Without the file the question comes again next time.
                let _ = learn_known_hosts_path(&self.host, self.port, &key, &file);
                return Ok(true);
            }
            Ok(false) => Problem::NewKey { kind: key.algorithm().to_string(), fingerprint },
            Err(russh::keys::Error::KeyChanged { line }) => Problem::ChangedKey { fingerprint, line },
            Err(e) => Problem::Refused(format!("{}: {e}", file.display())),
        };
        *crate::lock(&self.problem) = Some(problem);
        Ok(false)
    }
}

pub(crate) fn connect(server: &Server, secret: Option<&str>, trust: Option<&str>) -> Result<Arc<Live>, Problem> {
    runtime().block_on(async {
        let handle = greet(server, trust).await?;
        let mut session = Session { handle, server };
        limited(session.login(secret)).await??;
        let handle = session.handle;
        let open = async {
            let channel = handle.channel_open_session().await.map_err(lost)?;
            channel.request_subsystem(true, "sftp").await.map_err(lost)?;
            let config = russh_sftp::client::Config {
                max_concurrent_writes: 64,
                request_timeout_secs: crate::ANSWER,
                ..Default::default()
            };
            let sftp = SftpSession::new_with_config(channel.into_stream(), config).await;
            let sftp = sftp.map_err(|e| Problem::Refused(format!("SFTP: {e}")))?;
            let home = match sftp.canonicalize(".").await {
                Ok(home) => home.into_bytes(),
                Err(_) => b"/".to_vec(),
            };
            Ok::<_, Problem>((sftp, home))
        };
        let (sftp, home) = limited(open).await??;
        Ok(Arc::new(Live { handle, sftp, home, closing: Default::default() }))
    })
}

async fn limited<T>(f: impl Future<Output = T>) -> Result<T, Problem> {
    tokio::time::timeout(TIMEOUT, f).await.map_err(|_| Problem::Unreachable("timeout".into()))
}

fn lost(e: russh::Error) -> Problem {
    Problem::Unreachable(e.to_string())
}

async fn greet(server: &Server, trust: Option<&str>) -> Result<Handle<Client>, Problem> {
    let mut config = client::Config::default();
    // A broken line is noticed in about twenty seconds.
    config.keepalive_interval = Some(Duration::from_secs(6));
    config.keepalive_max = 2;
    config.nodelay = true;
    // The kind of the key that is known already comes first, as in OpenSSH;
    // otherwise the server would show another one, and it would seem to be new.
    let known = known_host_keys_path(&server.host, server.port, ssh_dir().join("known_hosts"));
    let known: Vec<_> = known.unwrap_or_default().into_iter().map(|k| k.1.algorithm()).collect();
    let mut order = config.preferred.key.to_vec();
    order.sort_by_key(|a| !known.iter().any(|k| k == a || (k.clone().is_rsa() && a.clone().is_rsa())));
    config.preferred.key = order.into();

    let problem = Arc::new(Mutex::new(None));
    let client = Client {
        host: server.host.clone(),
        port: server.port,
        trust: trust.map(str::to_string),
        problem: problem.clone(),
    };
    let address = (server.host.as_str(), server.port);
    let result = limited(client::connect(Arc::new(config), address, client)).await?;
    result.map_err(|e| crate::lock(&problem).take().unwrap_or_else(|| lost(e)))
}

struct Session<'a> {
    handle: Handle<Client>,
    server: &'a Server,
}

/// What has come out of one way to log in.
enum Tried {
    Accepted,
    Rejected(MethodSet),
}

impl From<AuthResult> for Tried {
    fn from(r: AuthResult) -> Self {
        match r {
            AuthResult::Success => Tried::Accepted,
            AuthResult::Failure { remaining_methods, .. } => Tried::Rejected(remaining_methods),
        }
    }
}

impl Session<'_> {
    async fn login(&mut self, secret: Option<&str>) -> Result<(), Problem> {
        match self.server.login {
            Login::Password => {
                let Some(secret) = secret else {
                    return Err(Problem::NeedSecret { passphrase: false, wrong: false });
                };
                match self.password(secret).await.map_err(lost)? {
                    true => Ok(()),
                    false => Err(Problem::NeedSecret { passphrase: false, wrong: true }),
                }
            }
            Login::Key => {
                let key = load_key(&self.server.key, secret)?;
                match self.key(key).await.map_err(lost)? {
                    Tried::Accepted => Ok(()),
                    Tried::Rejected(_) => Err(Problem::Refused(String::new())),
                }
            }
            Login::Auto => self.auto(secret).await,
        }
    }

    async fn password(&mut self, secret: &str) -> Result<bool, russh::Error> {
        let user = &self.server.user;
        let rest = match self.handle.authenticate_password(user, secret).await?.into() {
            Tried::Accepted => return Ok(true),
            Tried::Rejected(rest) => rest,
        };
        // Some servers ask for the same password only in this way.
        if !rest.contains(&MethodKind::KeyboardInteractive) {
            return Ok(false);
        }
        let mut answer = self.handle.authenticate_keyboard_interactive_start(user, None::<String>).await?;
        let mut told = false;
        loop {
            let prompts = match answer {
                KeyboardInteractiveAuthResponse::Success => return Ok(true),
                KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
                KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => prompts,
            };
            // The password is told once and only where it would not be seen.
            let mut texts = Vec::new();
            for p in &prompts {
                let hidden = !p.echo && !told;
                told |= hidden;
                texts.push(if hidden { secret.to_string() } else { String::new() });
            }
            answer = self.handle.authenticate_keyboard_interactive_respond(texts).await?;
        }
    }

    async fn key(&mut self, key: PrivateKey) -> Result<Tried, russh::Error> {
        let hash = match key.algorithm().is_rsa() {
            true => self.rsa_hash().await?,
            false => None,
        };
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        Ok(self.handle.authenticate_publickey(&self.server.user, key).await?.into())
    }

    /// Without an answer of the server the better one is taken.
    async fn rsa_hash(&self) -> Result<Option<HashAlg>, russh::Error> {
        Ok(self.handle.best_supported_rsa_hash().await?.unwrap_or(Some(HashAlg::Sha512)))
    }

    /// Like the program `ssh`: the agent, then the usual files.
    async fn auto(&mut self, secret: Option<&str>) -> Result<(), Problem> {
        if self.agents().await? {
            return Ok(());
        }
        let mut locked = false;
        for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
            let file = ssh_dir().join(name);
            if !file.is_file() {
                continue;
            }
            match load_key(&file, secret) {
                Ok(key) => {
                    if let Tried::Accepted = self.key(key).await.map_err(lost)? {
                        return Ok(());
                    }
                }
                Err(Problem::NeedSecret { .. }) => locked = true,
                Err(_) => {}
            }
        }
        match locked {
            true => Err(Problem::NeedSecret { passphrase: true, wrong: secret.is_some() }),
            false => Err(Problem::Refused(String::new())),
        }
    }

    #[cfg(unix)]
    async fn agents(&mut self) -> Result<bool, Problem> {
        match AgentClient::connect_env().await {
            Ok(agent) => self.agent(agent).await,
            Err(_) => Ok(false),
        }
    }

    #[cfg(windows)]
    async fn agents(&mut self) -> Result<bool, Problem> {
        let pipe = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent");
        if let Ok(Ok(agent)) = tokio::time::timeout(Duration::from_secs(1), pipe).await {
            if self.agent(agent).await? {
                return Ok(true);
            }
        }
        match AgentClient::connect_pageant().await {
            Ok(agent) => self.agent(agent).await,
            Err(_) => Ok(false),
        }
    }

    async fn agent<S>(&mut self, mut agent: AgentClient<S>) -> Result<bool, Problem>
    where
        S: russh::keys::agent::client::AgentStream + Unpin + Send + 'static,
    {
        let Ok(keys) = agent.request_identities().await else { return Ok(false) };
        for identity in keys {
            let AgentIdentity::PublicKey { key, .. } = identity else { continue };
            let hash = match key.algorithm().is_rsa() {
                true => self.rsa_hash().await.map_err(lost)?,
                false => None,
            };
            let user = &self.server.user;
            let tried = self.handle.authenticate_publickey_with(user, key, hash, &mut agent).await;
            if tried.is_ok_and(|r| r.success()) {
                return Ok(true);
            }
            if self.handle.is_closed() {
                return Err(Problem::Refused(String::new()));
            }
        }
        Ok(false)
    }
}

fn load_key(file: &Path, secret: Option<&str>) -> Result<PrivateKey, Problem> {
    // A key without a passphrase must not fail because one was entered.
    match load_secret_key(file, None) {
        Err(russh::keys::Error::KeyIsEncrypted) => {}
        Ok(key) => return Ok(key),
        Err(e) => return Err(Problem::BadKey(format!("{}: {e}", file.display()))),
    }
    let Some(secret) = secret else {
        return Err(Problem::NeedSecret { passphrase: true, wrong: false });
    };
    load_secret_key(file, Some(secret)).map_err(|_| Problem::NeedSecret { passphrase: true, wrong: true })
}

fn entry(server: &Server) -> Option<keyring::Entry> {
    keyring::Entry::new("Commander SSH", &format!("{}@{}:{}", server.user, server.host, server.port)).ok()
}

/// Puts the password into the key store of the system: the Credential Manager,
/// the Keychain or the Secret Service.
pub fn keep_secret(server: &Server, secret: &str) -> Result<(), String> {
    let entry = entry(server).ok_or_else(|| "no key store".to_string())?;
    entry.set_password(secret).map_err(|e| e.to_string())
}

pub fn forget_secret(server: &Server) {
    if let Some(e) = entry(server) {
        let _ = e.delete_credential();
    }
}

pub(crate) fn kept_secret(server: &Server) -> Option<String> {
    entry(server).filter(|_| server.remember)?.get_password().ok()
}
