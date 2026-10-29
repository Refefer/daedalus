use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use xiaozhi_local_server::audio::STT_RATE;
use xiaozhi_local_server::audio::resample::resample;
use xiaozhi_local_server::config::{self, Config, ServerConfig, Speed, SttConfig, TtsConfig};
use xiaozhi_local_server::stt::TranscribeOptions;
use xiaozhi_local_server::tts::{SynthesisOptions, VoiceChoice};
use xiaozhi_local_server::llm::{ChatMessage, LlmClient, Role};
use xiaozhi_local_server::state::{AppState, Engines};
use xiaozhi_local_server::{http, stt, tts, vad};

#[derive(Parser)]
#[command(name = "xzl", version, about = "Local voice server for xiaozhi devices")]
struct Cli {
    /// TOML file layered over the built-in defaults.
    #[arg(long, short, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the OTA + WebSocket server.
    Serve,
    /// Load everything, probe the LLM endpoint, and run a TTS → STT loopback.
    Check,
    /// Synthesize text to a WAV file with the configured TTS.
    Say {
        text: String,
        #[arg(long, short)]
        out: PathBuf,
        /// Voice name or speaker id (default: the configured voice).
        #[arg(long)]
        voice: Option<String>,
        /// Speaking rate, 0.25 to 4.0 (default: the configured speed).
        #[arg(long)]
        speed: Option<f32>,
    },
    /// Transcribe a WAV file with the configured STT.
    Transcribe { wav: PathBuf },
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_ansi(std::io::stdout().is_terminal())
        .init();
    let cli = Cli::parse();
    let path = cli.config.as_deref();
    let result = match cli.command {
        Command::Serve => serve(path).await,
        Command::Check => check(path).await,
        Command::Say { text, out, voice, speed } => say(path, &text, &out, voice.as_deref(), speed),
        Command::Transcribe { wav } => transcribe(path, &wav),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn load_engines(cfg: &Config) -> anyhow::Result<Engines> {
    let dir = &cfg.server.models_dir;
    let t = Instant::now();
    let stt = stt::spawn(&cfg.stt, dir, cfg.server.stt_workers.get()).context("loading STT")?;
    let tts = tts::spawn(&cfg.tts, dir, cfg.server.tts_workers.get()).context("loading TTS")?;
    let segmenter = vad::silero_factory(&cfg.vad, dir).context("loading VAD")?;
    info!("speech models loaded in {:.1}s", t.elapsed().as_secs_f32());
    Ok(Engines { stt, tts, segmenter })
}

async fn build_state(cfg: &Config) -> anyhow::Result<std::sync::Arc<AppState>> {
    let engines = load_engines(cfg)?;
    AppState::new(cfg.server.clone(), cfg.conversation.clone(), cfg.llm.clone(), cfg.gateway.clone(), engines).await
}

/// Returns an error if the endpoint is unreachable; warns if the model is not listed.
async fn probe_llm(llm: &LlmClient) -> anyhow::Result<()> {
    let models = llm.list_models().await?;
    if models.iter().any(|m| m == llm.model()) {
        info!(model = llm.model(), "LLM endpoint reachable");
    } else {
        warn!(model = llm.model(), available = ?models, "LLM endpoint does not list the configured model");
    }
    Ok(())
}

async fn serve(path: Option<&Path>) -> anyhow::Result<()> {
    let cfg = Config::load(path)?;
    let state = build_state(&cfg).await?;
    let llm = state.llm.clone();
    tokio::spawn(async move {
        if let Err(e) = probe_llm(&llm).await {
            warn!("LLM endpoint not reachable yet: {e:#}");
        }
    });
    let listener = tokio::net::TcpListener::bind(cfg.server.bind)
        .await
        .with_context(|| format!("binding {}", cfg.server.bind))?;
    info!("listening on {} (OTA: /xiaozhi/ota/, WebSocket: /xiaozhi/v1/)", cfg.server.bind);
    match (&cfg.gateway.enabled, &cfg.gateway.api_key) {
        (false, _) => info!("OpenAI-compatible gateway disabled"),
        (true, Some(_)) => info!("OpenAI-compatible gateway on /v1 (API key required)"),
        (true, None) => warn!("OpenAI-compatible gateway on /v1 is open to anyone who can reach this port"),
    }
    axum::serve(listener, http::router(state)).with_graceful_shutdown(shutdown_signal()).await?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
    tokio::select! {
        _ = ctrl_c => {}
        _ = term.recv() => {}
    }
    info!("shutting down");
}

async fn check(path: Option<&Path>) -> anyhow::Result<()> {
    let cfg = Config::load(path)?;
    let state = build_state(&cfg).await?;

    let phrase = "The quick brown fox jumps over the lazy dog.";
    let t = Instant::now();
    let speech = state.engines.tts.run(move |e| e.synthesize(phrase, &SynthesisOptions::default())).await??;
    let tts_time = t.elapsed();
    let secs = speech.samples.len() as f32 / speech.sample_rate as f32;
    let pcm = resample(&speech.samples, speech.sample_rate, STT_RATE);
    let t = Instant::now();
    let heard = state.engines.stt.run(move |e| e.transcribe(&pcm, STT_RATE, &TranscribeOptions::default())).await??;
    println!("TTS: {secs:.1}s of audio in {:.2}s", tts_time.as_secs_f32());
    println!("STT: {:?} in {:.2}s", heard, t.elapsed().as_secs_f32());

    let llm = &state.llm;
    probe_llm(llm).await.context("LLM endpoint")?;
    let t = Instant::now();
    let messages = [
        ChatMessage::new(Role::System, llm.system_prompt()),
        ChatMessage::new(Role::User, "Say hello in five words."),
    ];
    let mut stream = llm.stream_chat(&messages).await?;
    let mut reply = String::new();
    let mut first = None;
    while let Some(delta) = stream.next_delta().await {
        first.get_or_insert_with(|| t.elapsed());
        reply.push_str(&delta?);
    }
    println!(
        "LLM: {:?} (first token {:.2}s, total {:.2}s)",
        reply.trim(),
        first.unwrap_or_default().as_secs_f32(),
        t.elapsed().as_secs_f32()
    );
    if !heard.to_lowercase().contains("quick brown fox") {
        bail!("TTS → STT loopback did not round-trip");
    }
    Ok(())
}

fn say(path: Option<&Path>, text: &str, out: &Path, voice: Option<&str>, speed: Option<f32>) -> anyhow::Result<()> {
    let server: ServerConfig = config::load_section(path, "server")?;
    let tts_cfg: TtsConfig = config::load_section(path, "tts")?;
    let mut engine = tts::build(&tts_cfg, &server.models_dir)?;
    let options = SynthesisOptions {
        voice: match voice {
            Some(v) => engine.voices().resolve(v).map_err(anyhow::Error::msg)?,
            None => VoiceChoice::Default,
        },
        speed: match speed {
            Some(s) => Some(Speed::new(s).ok_or_else(|| anyhow::anyhow!("speed must be between 0.25 and 4.0"))?),
            None => None,
        },
    };
    let t = Instant::now();
    let speech = engine.synthesize(text, &options)?;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: speech.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(out, spec)?;
    for s in &speech.samples {
        w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    w.finalize()?;
    let secs = speech.samples.len() as f32 / speech.sample_rate as f32;
    println!("wrote {} ({secs:.1}s audio in {:.2}s)", out.display(), t.elapsed().as_secs_f32());
    Ok(())
}

fn transcribe(path: Option<&Path>, wav: &Path) -> anyhow::Result<()> {
    let server: ServerConfig = config::load_section(path, "server")?;
    let stt_cfg: SttConfig = config::load_section(path, "stt")?;
    let mut engine = stt::build(&stt_cfg, &server.models_dir)?;
    let mut reader = hound::WavReader::open(wav).with_context(|| format!("opening {}", wav.display()))?;
    let spec = reader.spec();
    let raw: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|s| s.map(|v| v as f32 / scale)).collect::<Result<_, _>>()?
        }
    };
    let mono: Vec<f32> = raw
        .chunks(spec.channels as usize)
        .map(|c| c.iter().sum::<f32>() / c.len() as f32)
        .collect();
    let pcm = resample(&mono, spec.sample_rate, STT_RATE);
    let t = Instant::now();
    let text = engine.transcribe(&pcm, STT_RATE, &TranscribeOptions::default())?;
    println!("{text}");
    eprintln!("({:.2}s)", t.elapsed().as_secs_f32());
    Ok(())
}
