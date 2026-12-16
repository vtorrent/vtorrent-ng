use snow::StatelessTransportState;

use crate::error::{ChatError, Result};
use crate::noise::snow_error;

const MAX_NOISE_MESSAGE: usize = 65_535;
const TAG_LEN: usize = 16;

/// 64-bit sliding replay window for explicit transport nonces.
#[derive(Default, Debug)]
pub struct ReplayWindow {
    highest: Option<u64>,
    seen: u64,
}

impl ReplayWindow {
    /// Create an empty replay window.
    pub fn new() -> Self {
        Self::default()
    }

    /// Accept a nonce once if it is new and within the window.
    pub fn accept(&mut self, nonce: u64) -> bool {
        let Some(highest) = self.highest else {
            self.highest = Some(nonce);
            self.seen = 0;
            return true;
        };
        if nonce > highest {
            let delta = nonce - highest;
            self.seen = match delta {
                0..=63 => (self.seen << delta) | (1u64 << (delta - 1)),
                64 => 1u64 << 63,
                _ => 0,
            };
            self.highest = Some(nonce);
            return true;
        }
        let distance = highest - nonce;
        if distance == 0 || distance > 64 {
            return false;
        }
        let bit = 1u64 << (distance - 1);
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }

    /// Highest accepted nonce, if any.
    pub fn highest(&self) -> Option<u64> {
        self.highest
    }
}

/// Encrypted stateless transport session with explicit per-direction nonces.
pub struct Session {
    transport: StatelessTransportState,
    session_id: [u8; 16],
    send_nonce: u64,
    replay: ReplayWindow,
}

impl Session {
    pub(crate) fn new(transport: StatelessTransportState, session_id: [u8; 16]) -> Self {
        Self {
            transport,
            session_id,
            send_nonce: 0,
            replay: ReplayWindow::new(),
        }
    }

    /// Session identifier bound into the handshake prologue.
    pub fn session_id(&self) -> [u8; 16] {
        self.session_id
    }

    /// Encrypt a message with associated data and return its nonce and ciphertext.
    pub fn seal(&mut self, ad: &[u8], plaintext: &[u8]) -> Result<(u64, Vec<u8>)> {
        if plaintext.len() + TAG_LEN > MAX_NOISE_MESSAGE {
            return Err(ChatError::Noise("transport plaintext too large".into()));
        }
        let nonce = self.send_nonce;
        let next = nonce.checked_add(1).ok_or(ChatError::SessionExhausted)?;
        let mut ciphertext = vec![0u8; plaintext.len() + TAG_LEN];
        let len = self
            .transport
            .write_message_with_additional_data(nonce, ad, plaintext, &mut ciphertext)
            .map_err(snow_error)?;
        ciphertext.truncate(len);
        self.send_nonce = next;
        Ok((nonce, ciphertext))
    }

    /// Authenticate and decrypt a message, rejecting replays.
    pub fn open(&mut self, nonce: u64, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>> {
        if ciphertext.len() > MAX_NOISE_MESSAGE {
            return Err(ChatError::Noise("transport ciphertext too large".into()));
        }
        let mut plaintext = vec![0u8; ciphertext.len()];
        let len = self
            .transport
            .read_message_with_additional_data(nonce, ad, ciphertext, &mut plaintext)
            .map_err(snow_error)?;
        if !self.replay.accept(nonce) {
            return Err(ChatError::Replay);
        }
        plaintext.truncate(len);
        Ok(plaintext)
    }
}

#[cfg(test)]
mod tests {
    use crate::identity::{ChatIdentity, ChatNetwork, ChatSecrets};
    use crate::noise::Handshake;
    use crate::session::{ReplayWindow, Session};

    fn identity(tag: u8) -> ChatIdentity {
        let secrets = ChatSecrets::from_parts(
            [tag; 16],
            [tag.wrapping_add(1); 32],
            [tag.wrapping_add(2); 32],
            [tag.wrapping_add(3); 32],
            1_700_000_000,
        );
        ChatIdentity::from_secrets(&secrets).unwrap()
    }

    fn session_pair() -> (Session, Session) {
        let initiator_id = identity(0x11);
        let responder_id = identity(0x22);
        let session_id = [0x44; 16];
        let initiator_overlay = [0xaa; 32];
        let responder_overlay = [0xbb; 32];
        let mut initiator = Handshake::initiator(
            &initiator_id,
            responder_id.noise_public(),
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        let mut responder = Handshake::responder(
            &responder_id,
            ChatNetwork::Testnet,
            session_id,
            initiator_overlay,
            responder_overlay,
        )
        .unwrap();
        let first = initiator.write(b"one").unwrap();
        assert_eq!(responder.read(&first).unwrap(), b"one");
        let second = responder.write(b"two").unwrap();
        assert_eq!(initiator.read(&second).unwrap(), b"two");
        (
            initiator.into_session().unwrap(),
            responder.into_session().unwrap(),
        )
    }

    #[test]
    fn stateless_session_reorders_and_rejects_replay() {
        let (mut sender, mut receiver) = session_pair();
        let mut ciphertexts = Vec::new();
        for index in 0u64..=5 {
            let (nonce, ciphertext) = sender
                .seal(b"ad", format!("message-{index}").as_bytes())
                .unwrap();
            assert_eq!(nonce, index);
            ciphertexts.push(ciphertext);
        }

        assert_eq!(
            receiver.open(5, b"ad", &ciphertexts[5]).unwrap(),
            b"message-5"
        );
        assert_eq!(
            receiver.open(1, b"ad", &ciphertexts[1]).unwrap(),
            b"message-1"
        );
        assert_eq!(
            receiver.open(0, b"ad", &ciphertexts[0]).unwrap(),
            b"message-0"
        );
        assert!(receiver.open(1, b"ad", &ciphertexts[1]).is_err());

        let (mut sender, mut receiver) = session_pair();
        let (_, first_ciphertext) = sender.seal(b"ad", b"first").unwrap();
        let mut last_nonce = 0u64;
        for _ in 1..=65 {
            let (nonce, _) = sender.seal(b"ad", b"later").unwrap();
            last_nonce = nonce;
        }
        assert_eq!(last_nonce, 65);
        let (_, last_ciphertext) = sender.seal(b"ad", b"latest").unwrap();
        assert_eq!(
            receiver.open(66, b"ad", &last_ciphertext).unwrap(),
            b"latest"
        );
        assert!(receiver.open(0, b"ad", &first_ciphertext).is_err());
    }

    #[test]
    fn session_rejects_modified_associated_data() {
        let (mut sender, mut receiver) = session_pair();
        let (nonce, ciphertext) = sender.seal(b"header", b"payload").unwrap();
        assert!(receiver.open(nonce, b"other", &ciphertext).is_err());
        assert_eq!(
            receiver.open(nonce, b"header", &ciphertext).unwrap(),
            b"payload"
        );

        let mut window = ReplayWindow::default();
        assert_eq!(window.highest(), None);
        assert!(window.accept(0));
        assert_eq!(window.highest(), Some(0));
        assert!(!window.accept(0));
    }
}
