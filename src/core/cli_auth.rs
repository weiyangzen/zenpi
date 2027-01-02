//! CLI interactive login/auth flows, backend factory, and status printers.

use std::{
    env,
    io::{BufRead, IsTerminal, Write},
    time::{Duration, Instant},
};

use super::cli::CliOptions;
use super::session_ops::display_option;
use crate::{
    backend::{Backend, EchoBackend, OpenAiCompatibleBackend, OpenAiWireApi},
    error::ZenpiError,
};

/// Read one API key from standard input.
///
/// Keys are never taken from the argument list: argv is visible to other
/// processes and lands in shell history.  Nothing read here is echoed, logged,
/// or included in an error message.
pub(super) fn read_api_key_from_stdin() -> Result<String, ZenpiError> {
    if std::io::stdin().is_terminal() {
        eprint!("paste the API key, then press enter: ");
        let _ = std::io::stderr().flush();
    }
    let mut line = String::new();
    let read = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|_| ZenpiError::arguments("could not read the API key from standard input"))?;
    if read == 0 {
        return Err(ZenpiError::arguments(
            "no API key on standard input; pass it with --stdin",
        ));
    }
    let key = line.trim_end_matches(['\n', '\r']).to_owned();
    if key.trim().is_empty() {
        return Err(ZenpiError::arguments("the supplied API key is empty"));
    }
    Ok(key)
}

pub(super) fn print_auth_add_report(
    report: &crate::config::AuthAddReport,
    json: bool,
) -> Result<(), ZenpiError> {
    if json {
        println!(
            "{}",
            serde_json::to_string(report)
                .map_err(|error| ZenpiError::Message(error.to_string()))?
        );
        return Ok(());
    }
    // Human output goes to stderr so stdout stays machine-readable.
    eprintln!(
        "stored {} ({}) for {}; profile `{}` {}",
        report.credential_id,
        report.kind,
        report.provider,
        report.alias,
        if report.profile_bound {
            "bound"
        } else {
            "NOT bound"
        }
    );
    for destination in &report.destinations {
        eprintln!(
            "  authorized: {}{} protocols={} headers={}",
            destination.origin,
            destination.path_prefix,
            destination.protocols.join(","),
            destination.headers.join(",")
        );
    }
    Ok(())
}

fn login_state_label(state: crate::auth::LoginState) -> &'static str {
    match state {
        crate::auth::LoginState::Preparing => "preparing login",
        crate::auth::LoginState::AwaitingAuthorization => "waiting for authorization",
        crate::auth::LoginState::Exchanging => "exchanging the authorization code",
        crate::auth::LoginState::Committing => "storing the credential",
        crate::auth::LoginState::Succeeded => "login succeeded",
        crate::auth::LoginState::Cancelled => "login cancelled",
        crate::auth::LoginState::Failed => "login failed",
        crate::auth::LoginState::CommitUncertain => "credential commit is uncertain",
    }
}

/// One event from the login flow, handed to the terminal host.
enum CliLoginEvent {
    Browser {
        flow_id: crate::auth::LoginFlowId,
        prompt_id: u64,
        url: String,
        manual: crate::auth::callback::ManualSubmission,
    },
    Device {
        uri: &'static str,
        code: String,
    },
    Notice(crate::auth::LoginState),
    Dismissed,
    Pasted(String),
    Finished(Box<crate::auth::LoginOutcome>),
}

/// Open a URL in the platform browser.  Best effort: a missing opener never
/// fails a login, because the URL is printed either way.
fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let opener = "xdg-open";
    #[cfg(windows)]
    let opener = "explorer";
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Forward pasted redirect URIs to the login flow.  The thread ends at EOF, so
/// a non-interactive stdin simply never supplies a manual code.
fn spawn_stdin_reader(sender: std::sync::mpsc::Sender<CliLoginEvent>) {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(std::io::stdin());
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    if sender.send(CliLoginEvent::Pasted(line.clone())).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

/// Drive one interactive Codex login from the terminal.
///
/// The authorization URL and any device code are written to stderr only; they
/// never reach a journal, a log, or a status response.  The flow runs on a
/// worker thread so the loopback callback keeps being pumped while this thread
/// waits for a pasted redirect URI.
///
/// Cancellation is the process's own SIGINT — exiting closes the callback
/// listener — and `LoginControl` bounds the whole flow to 15 minutes.
pub(crate) fn run_cli_codex_login(
    paths: &crate::config::ConfigPaths,
    device: bool,
    no_browser: bool,
    alias: Option<&str>,
    model: Option<&str>,
) -> Result<(), ZenpiError> {
    let store = crate::config::credential_store(paths, true)?;
    let credential_id = crate::auth::store::CredentialStore::new_credential_id()
        .map_err(|error| ZenpiError::Message(error.to_string()))?;
    let (sender, receiver) = std::sync::mpsc::channel::<CliLoginEvent>();

    let worker_sender = sender.clone();
    let worker_id = credential_id.clone();
    let worker = std::thread::spawn(move || {
        let credential_id = worker_id;
        let cancelled = || false;
        let mut admission = |_kind: crate::auth::AuthHttpKind| Ok(());
        let mut interaction = |event: crate::auth::AuthInteraction| {
            let converted = match event {
                crate::auth::AuthInteraction::Notify { state, .. } => CliLoginEvent::Notice(state),
                crate::auth::AuthInteraction::Prompt {
                    flow_id,
                    prompt_id,
                    prompt,
                } => match prompt {
                    crate::auth::AuthPrompt::Browser {
                        authorization_url,
                        manual,
                    } => CliLoginEvent::Browser {
                        flow_id,
                        prompt_id,
                        url: authorization_url,
                        manual,
                    },
                    crate::auth::AuthPrompt::Device {
                        verification_uri,
                        user_code,
                    } => CliLoginEvent::Device {
                        uri: verification_uri,
                        code: user_code,
                    },
                },
                crate::auth::AuthInteraction::CancelPrompt => CliLoginEvent::Dismissed,
            };
            // A closed receiver means the host gave up: fail the interaction
            // rather than blocking the flow forever.
            worker_sender
                .send(converted)
                .map_err(|_| crate::auth::AuthError::InteractionFailed)
        };
        let mut control = crate::auth::LoginControl::new(
            &cancelled,
            Instant::now() + Duration::from_secs(15 * 60),
            MAX_CLI_LOGIN_SENDS,
            &mut admission,
            &mut interaction,
        );
        let request = crate::auth::LoginRequest {
            store: &store,
            credential_id: &credential_id,
            expected_revision: None,
        };
        let outcome = if device {
            crate::auth::codex::begin_device_login()
                .and_then(|flow| crate::auth::codex::login_device(flow, request, &mut control))
        } else {
            crate::auth::codex::begin_browser_login()
                .and_then(|flow| crate::auth::codex::login_browser(flow, request, &mut control))
        };
        let _ = worker_sender.send(CliLoginEvent::Finished(Box::new(outcome)));
    });

    let stdin = (!device).then(|| spawn_stdin_reader(sender.clone()));
    // The manual code is only meaningful for the prompt that is currently open.
    let mut pending = None;
    let outcome = loop {
        let Ok(event) = receiver.recv() else {
            break Err(crate::auth::AuthError::LoginFailed);
        };
        match event {
            CliLoginEvent::Browser {
                flow_id,
                prompt_id,
                url,
                manual,
            } => {
                eprintln!("authorize this login to continue:\n  {url}");
                if !no_browser {
                    open_browser(&url);
                }
                eprintln!(
                    "if the browser did not complete it, paste the redirect URL here and press enter"
                );
                pending = Some((flow_id, prompt_id, manual));
            }
            CliLoginEvent::Device { uri, code, .. } => {
                eprintln!("open {uri} and enter code: {code}");
            }
            CliLoginEvent::Notice(state) => eprintln!("{}", login_state_label(state)),
            CliLoginEvent::Dismissed => pending = None,
            CliLoginEvent::Pasted(line) => {
                if let Some((flow_id, prompt_id, manual)) = &pending {
                    match manual.submit(flow_id, *prompt_id, line.trim()) {
                        Ok(()) => pending = None,
                        // A late paste after the browser won is not an error the
                        // user needs to see; anything else is worth reporting.
                        Err(crate::auth::AuthError::StalePrompt) => {}
                        Err(error) => eprintln!("the pasted code was rejected: {error}"),
                    }
                }
            }
            CliLoginEvent::Finished(result) => break *result,
        }
    };
    let _ = stdin;
    let _ = worker.join();

    outcome.map_err(|error| ZenpiError::Message(format!("login failed: {error}")))?;

    let alias = alias.unwrap_or("codex");
    let binding = crate::config::bind_credential_profile(
        paths,
        alias,
        "openai-codex",
        model,
        None,
        "oauth",
        &credential_id,
        None,
        None,
    );
    if let Err(error) = binding {
        return Err(ZenpiError::Message(format!(
            "credential {credential_id} was stored but profile `{alias}` was not bound: {error}"
        )));
    }
    eprintln!("stored {credential_id}; profile `{alias}` bound");
    Ok(())
}

/// HTTP sends one CLI login may make.  The browser flow needs a single code
/// exchange; the device flow polls, so it needs a bounded budget rather than a
/// single attempt.
const MAX_CLI_LOGIN_SENDS: u32 = 256;

pub(super) fn make_backend(options: &CliOptions) -> Result<Box<dyn Backend>, ZenpiError> {
    match options.backend.as_str() {
        "echo" if options.backend_explicit && cfg!(feature = "dev-fixtures") => {
            Ok(Box::new(EchoBackend))
        }
        "echo" => Err(ZenpiError::arguments(
            "echo is a test fixture; rebuild with --features dev-fixtures and pass --backend echo",
        )),
        "openai" | "anthropic" | "google" => {
            let effective = crate::config::resolve_workspace(
                &crate::config::ConfigOverrides {
                    profile: options.profile.clone(),
                    backend: options.backend_explicit.then(|| options.backend.clone()),
                    model: options.model.clone(),
                    ..crate::config::ConfigOverrides::default()
                },
                Some(&env::current_dir()?),
            )?;
            let allow_unconfigured = options.mode == super::cli::RunMode::Headless
                && !options.backend_explicit
                && options.profile.is_none();
            backend_from_effective_inner(effective, allow_unconfigured)
        }
        other => Err(ZenpiError::arguments(format!(
            "unknown backend `{other}` (expected echo, openai, anthropic or google)"
        ))),
    }
}

/// Build a backend for a named profile without disturbing the running one.
///
/// A candidate is constructed and validated before the owner is asked to swap,
/// so a profile that cannot be resolved, or whose credential is missing, leaves
/// the running connection exactly as it was.
pub(crate) fn connection_candidate(
    profile: &str,
    model: Option<&str>,
) -> Result<Box<dyn Backend>, ZenpiError> {
    let effective = crate::config::resolve_default(&crate::config::ConfigOverrides {
        profile: Some(profile.to_owned()),
        model: model.map(str::to_owned),
        ..crate::config::ConfigOverrides::default()
    })?;
    backend_from_effective(effective)
}

pub(super) fn backend_from_effective(
    effective: crate::config::EffectiveConfig,
) -> Result<Box<dyn Backend>, ZenpiError> {
    backend_from_effective_inner(effective, false)
}

fn backend_from_effective_inner(
    effective: crate::config::EffectiveConfig,
    allow_unconfigured: bool,
) -> Result<Box<dyn Backend>, ZenpiError> {
    if let Some(connection) = effective.provider_connection(1)? {
        let paths = crate::config::ConfigPaths::discover()?;
        // The store opens every path component with O_NOFOLLOW, so an ancestor
        // that is a link (macOS `/var` and `/tmp`) has to be resolved first;
        // without that, an explicit connection cannot start under any temp
        // home.  `credential_store` is the same helper the config commands use.
        let store = crate::config::credential_store(&paths, false)?;
        let registry =
            crate::providers::registry::ModelRegistry::with_overrides(&effective.model_overrides)
                .map_err(|error| ZenpiError::Message(error.to_string()))?;
        // A profile that names no model uses the provider default (ZE-222).
        let model = effective
            .model
            .or_else(|| {
                crate::providers::registry::default_model(&connection.provider).map(str::to_owned)
            })
            .ok_or_else(|| ZenpiError::arguments("explicit connection requires a model"))?;
        let backend = OpenAiCompatibleBackend::from_connection(
            connection,
            store,
            registry,
            model,
            effective.model_reasoning_effort,
            effective.model_verbosity,
            std::time::Duration::from_secs(effective.timeout_seconds.unwrap_or(120)),
        )?
        .with_max_retries(effective.max_retries.unwrap_or(2))?;
        return Ok(Box::new(backend));
    }
    if !matches!(
        effective.backend.as_str(),
        "openai" | "anthropic" | "google"
    ) {
        return Err(ZenpiError::arguments(
            "unsupported production provider backend",
        ));
    }
    if allow_unconfigured
        && (effective.base_url.is_none()
            || (effective.requires_openai_auth && effective.api_key.is_none())
            || effective.model.is_none())
    {
        return Ok(Box::new(crate::backend::UnconfiguredBackend));
    }
    let base_url = effective.base_url.ok_or_else(|| {
        ZenpiError::arguments(
            "no provider URL configured; run `zenpi config import-codex` or set ZENPI_BASE_URL",
        )
    })?;
    let api_key = if effective.requires_openai_auth {
        Some(effective.api_key.ok_or_else(|| {
                    ZenpiError::arguments(
                        "no provider API key configured; run `zenpi config import-codex` or set ZENPI_API_KEY",
                    )
                })?)
    } else {
        effective.api_key
    };
    let model = effective.model.ok_or_else(|| {
        ZenpiError::arguments(
            "no provider model configured; run `zenpi config import-codex` or set ZENPI_MODEL",
        )
    })?;
    let wire_api = effective
        .wire_api
        .as_deref()
        .unwrap_or(if effective.backend == "google" {
            "google_generative_ai"
        } else if effective.backend == "anthropic" {
            "anthropic_messages"
        } else {
            "responses"
        })
        .parse::<OpenAiWireApi>()?;
    let registry =
        crate::providers::registry::ModelRegistry::with_overrides(&effective.model_overrides)
            .map_err(|error| ZenpiError::Message(error.to_string()))?;
    if effective.backend == "anthropic" && wire_api != OpenAiWireApi::AnthropicMessages {
        return Err(ZenpiError::arguments(
            "anthropic backend requires anthropic_messages wire",
        ));
    }
    if effective.backend == "google" && wire_api != OpenAiWireApi::GoogleGenerativeAi {
        return Err(ZenpiError::arguments(
            "google backend requires google_generative_ai wire",
        ));
    }
    let provider = effective.provider.unwrap_or_else(|| {
        if wire_api == OpenAiWireApi::GoogleGenerativeAi {
            return "google".into();
        }
        if wire_api == OpenAiWireApi::AnthropicMessages {
            "anthropic".into()
        } else {
            "openai".into()
        }
    });
    // Fault tolerance: a configured reasoning effort that the selected
    // model/wire does not advertise must not brick startup. Drop it (a stale
    // copied config or an uncatalogued model is common) and keep the model;
    // explicit runtime `/reasoning` stays strict.
    let mut reasoning_effort = effective.model_reasoning_effort;
    if let Some(effort) = reasoning_effort.clone()
        && let Ok(descriptor) = registry.resolve(&provider, &model)
        && descriptor
            .validate_reasoning(
                crate::backend::ProviderCapabilities::for_wire_api(wire_api),
                Some(effort.as_str()),
            )
            .is_err()
    {
        eprintln!(
            "zenpi: ignoring configured reasoning effort `{effort}`: not supported by {provider}/{model}"
        );
        reasoning_effort = None;
    }
    let backend = OpenAiCompatibleBackend::from_values_with_settings_and_timeout(
        base_url,
        api_key,
        model,
        wire_api,
        reasoning_effort,
        effective.model_verbosity,
        std::time::Duration::from_secs(effective.timeout_seconds.unwrap_or(120)),
    )?
    .with_max_retries(effective.max_retries.unwrap_or(2))?
    .with_model_registry(provider, registry)?;
    Ok(Box::new(backend))
}

pub(super) fn print_help() {
    #[cfg(feature = "remote")]
    println!(
        "zenpi host pair [--bind IP:PORT] [--advertise IP] [--tailnet] [--identity PATH] [--duration-seconds 1..300] [--plain] [--workspace PATH --session PATH [--desktop | --list-projects]] [--list-devices [--json] | --revoke-device ID]"
    );
    println!(
        "zenpi [--version] [--solo | --mode tui|solo|headless] [--session PATH | -s NAME|ID | -c | --auto-resume | --no-session] [--auto] [--slim-events] [--no-usage-ledger] [--max-resident-sessions N] [--eof-drain-secs N] [--max-tool-iterations N] [--tools a,b|none] [--backend openai|anthropic|google] [--profile NAME] [--model NAME]"
    );
    println!("zenpi usage [--json] [--since YYYY-MM-DD] [--until YYYY-MM-DD] [--root PATH]");
    println!("zenpi config import-codex [--profile NAME]");
    println!("zenpi config doctor [--profile NAME] [--json]");
    println!("zenpi config list [--json] | config use NAME");
    println!("zenpi config auth list [--json]");
    println!(
        "zenpi config add auth apikey BASE_URL PROVIDER --stdin [--wire W] [--header H] [--alias NAME] [--model NAME]"
    );
    println!(
        "zenpi config add auth codex [EMAIL] [--alias NAME] [--model NAME] [--device | --no-browser]"
    );
    println!("zenpi pair import-codex|status|revoke --yes [--profile NAME]");
    println!("zenpi session list [--json] | inspect PATH [--json]");
    println!("zenpi session fork|export|import SOURCE DESTINATION");
    println!("zenpi session gc --retain-newest N --older-than-seconds N --yes");
    println!("zenpi extension list [--json] | install|upgrade PATH");
    println!("zenpi extension disable|enable|remove NAME");
    println!(
        "default provider: ~/.zenpi (or read-only ~/.codex fallback); echo exists only in dev-fixtures builds"
    );
}

pub(super) fn command_source_destination(options: &CliOptions) -> Result<(&str, &str), ZenpiError> {
    let source = options
        .command_value
        .as_deref()
        .ok_or_else(|| ZenpiError::arguments("session command requires SOURCE"))?;
    let destination = options
        .command_value2
        .as_deref()
        .ok_or_else(|| ZenpiError::arguments("session command requires DESTINATION"))?;
    Ok((source, destination))
}

pub(super) fn print_session_summary(summary: &crate::session::SessionSummary) {
    println!(
        "session={} path={} turns={} events={} handoffs={} warnings={} next_seq={}",
        summary.session_id,
        summary.path,
        summary.turn_count,
        summary.event_count,
        summary.handoff_count,
        summary.recovery_warnings,
        summary.next_seq,
    );
}

pub(super) fn print_config_status(report: &crate::config::ConfigStatus) {
    println!("profile={}", display_option(report.profile.as_deref()));
    println!("ready={}", report.is_ready());
    println!("backend={}", report.backend);
    println!("provider={}", display_option(report.provider.as_deref()));
    println!("base_url={}", display_option(report.base_url.as_deref()));
    println!("wire_api={}", display_option(report.wire_api.as_deref()));
    println!("model={}", display_option(report.model.as_deref()));
    println!("requires_openai_auth={}", report.requires_openai_auth);
    println!("supports_websockets={}", report.supports_websockets);
    println!(
        "api_key={}",
        if report.api_key_present {
            "present"
        } else {
            "missing"
        }
    );
}
