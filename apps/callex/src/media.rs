use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use anyhow::bail;
use codex_realtime_webrtc::AudioState;
use codex_realtime_webrtc::Message;
use codex_realtime_webrtc::callex_protocol::ADDRESS;
use codex_realtime_webrtc::callex_protocol::VERSION;
use codex_realtime_webrtc::callex_protocol::read_message;
use codex_realtime_webrtc::callex_protocol::write_message;
use codex_realtime_webrtc::native::AUDIO_PERIOD;
use codex_realtime_webrtc::native::NativeVoice;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::net::tcp::WriteHalf;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use tokio::time::interval;
use tokio::time::timeout;

use crate::control::forward_messages;

const STARTUP: Duration = Duration::from_secs(30);
const HELLO: Duration = Duration::from_secs(2);
const SETUP_COMMAND: Duration = Duration::from_secs(30);
const OFFER: Duration = Duration::from_secs(18);
const CLOSE: Duration = Duration::from_secs(3);
const REPLY: Duration = Duration::from_secs(3);

pub async fn run() -> Result<()> {
    let listener = TcpListener::bind(ADDRESS)
        .await
        .context("binding the Callex control socket")?;
    let mut stream = timeout(STARTUP, accept_owner(&listener))
        .await
        .context("timed out waiting for Codex")??;
    let (mut input, mut output) = stream.split();
    let (commands, receive_commands) = mpsc::channel(1);
    let (replies, receive_replies) = mpsc::channel(1);
    let writer = write_replies(&mut output, receive_replies);
    tokio::pin!(writer);
    let mut media = NativeVoice::default();
    let mut started = false;

    let outcome = tokio::select! {
        biased;
        result = forward_messages(&mut input, commands) => {
            result.context("reading the Callex control socket").map(|()| None)
        }
        result = &mut writer => result.and_then(|()| bail!("Callex reply channel closed")),
        result = run_session(&mut media, &replies, receive_commands, &mut started) => result.map(Some),
    };

    let end_cue = (started && outcome.is_ok()).then_some(crate::tones::STOP);
    let closed = timeout(CLOSE, media.close(end_cue)).await;
    // Release the address before a terminal reply so Codex can retry immediately.
    drop(listener);
    let reply = outcome?;
    closed.context("timed out closing Callex media")??;
    if let Some(reply) = reply {
        queue_reply(&replies, reply)?;
        drop(replies);
        // Use the same writer to finish any in-flight frame and the last reply.
        writer.await?;
    }
    Ok(())
}

async fn accept_owner(listener: &TcpListener) -> Result<TcpStream> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        // A probe that closes without a valid greeting does not claim the VM.
        if let Ok(Ok(Some(Message::Hello {
            protocol: VERSION, ..
        }))) = timeout(HELLO, read_message(&mut stream)).await
        {
            return Ok(stream);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    Offered,
    Negotiated,
    DevicesOpened,
    Active,
}

async fn run_session(
    media: &mut NativeVoice,
    replies: &mpsc::Sender<Message>,
    mut commands: mpsc::Receiver<Message>,
    started: &mut bool,
) -> Result<Message> {
    queue_reply(replies, Message::Ready {})?;
    let mut phase = Phase::Ready;
    let mut timer = interval(AUDIO_PERIOD);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut peaks = AudioState::default();

    loop {
        let command = if phase == Phase::Active {
            tokio::select! {
                biased;
                command = commands.recv() => command,
                _ = timer.tick() => {
                    let state = media.service_audio().await.context("servicing Callex media")?;
                    peaks.microphone_peak = peaks.microphone_peak.max(state.microphone_peak);
                    peaks.speaker_peak = peaks.speaker_peak.max(state.speaker_peak);
                    continue;
                }
            }
        } else {
            timeout(SETUP_COMMAND, commands.recv())
                .await
                .context("timed out waiting for Callex setup command")?
        };
        let reply = match command {
            Some(Message::StartTransport {}) if phase == Phase::Ready => {
                let sdp = timeout(OFFER, media.start_transport())
                    .await
                    .context("timed out creating the Callex offer")??;
                phase = Phase::Offered;
                Message::Offer { sdp }
            }
            Some(Message::ApplyAnswer { sdp }) if phase == Phase::Offered => {
                if !media.apply_answer(sdp).await? {
                    return Ok(Message::TransportTimedOut {});
                }
                phase = Phase::Negotiated;
                Message::TransportReady {}
            }
            Some(Message::OpenDevices { selection }) if phase == Phase::Negotiated => {
                media.open_devices(selection).await?;
                phase = Phase::DevicesOpened;
                Message::DevicesOpened {}
            }
            Some(Message::SetAudioControls { controls })
                if matches!(phase, Phase::DevicesOpened | Phase::Active) =>
            {
                media.set_audio_controls(controls).await?;
                if controls.microphone_muted {
                    peaks.microphone_peak = 0;
                }
                if controls.speaker_suppressed {
                    peaks.speaker_peak = 0;
                }
                if phase == Phase::DevicesOpened {
                    media.play_cue(crate::tones::START);
                    timer.reset_immediately();
                    phase = Phase::Active;
                    *started = true;
                }
                Message::AudioControlsApplied {}
            }
            Some(Message::InspectAudio {}) if phase == Phase::Active => Message::AudioState {
                state: std::mem::take(&mut peaks),
            },
            Some(Message::Close {}) => return Ok(Message::Closed {}),
            Some(_) => bail!("out of order Callex control command"),
            None => bail!("Callex control channel closed"),
        };
        queue_reply(replies, reply)?;
    }
}

fn queue_reply(replies: &mpsc::Sender<Message>, reply: Message) -> Result<()> {
    replies
        .try_send(reply)
        .map_err(|_| anyhow::anyhow!("Callex accepts one pending control reply"))
}

async fn write_replies(
    output: &mut WriteHalf<'_>,
    mut replies: mpsc::Receiver<Message>,
) -> Result<()> {
    while let Some(reply) = replies.recv().await {
        timeout(REPLY, write_message(output, &reply))
            .await
            .context("timed out writing the Callex control reply")?
            .context("writing the Callex control reply")?;
    }
    Ok(())
}
