use std::io;

use codex_realtime_webrtc::Message;
use codex_realtime_webrtc::callex_protocol::read_message;
use tokio::io::AsyncRead;
use tokio::sync::mpsc;

// Poll this future for the lifetime of the connection. In particular, a media
// tick must never cancel a partially read control frame.
pub async fn forward_messages(
    reader: &mut (impl AsyncRead + Unpin),
    commands: mpsc::Sender<Message>,
) -> io::Result<()> {
    while let Some(message) = read_message(reader).await.map_err(|error| error.kind())? {
        commands
            .try_send(message)
            .map_err(|_| io::Error::other("Callex accepts one pending control command"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use codex_realtime_webrtc::encode_frame;
    use tokio::io::AsyncWriteExt;
    use tokio::io::duplex;
    use tokio::time::interval;

    use super::*;

    #[tokio::test]
    async fn partially_read_control_survives_media_ticks() -> io::Result<()> {
        let (mut client, mut server) = duplex(128);
        let (send, mut receive) = mpsc::channel(1);
        let reader = forward_messages(&mut server, send);
        let frame = encode_frame(&Message::InspectAudio {})?;

        let session = async {
            client.write_all(&frame[..7]).await?;
            let mut media = interval(Duration::from_millis(1));
            for _ in 0..3 {
                media.tick().await;
                assert!(receive.try_recv().is_err());
            }
            client.write_all(&frame[7..]).await?;
            assert_eq!(receive.recv().await, Some(Message::InspectAudio {}));
            client.shutdown().await
        };

        tokio::try_join!(reader, session)?;
        Ok(())
    }
}
