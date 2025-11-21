//use nom_derive::Nom;
//use zerocopy::IntoBytes;
use zerocopy::little_endian::U16;

use crate::FromBytes;
use crate::L3_CMD_DATA_SIZE_MAX;
//use crate::L3_RES_SIZE_SIZE;
//use crate::L3_TAG_SIZE;
use crate::ParsingError;
use crate::RemoteTropic01;
use crate::crypto::CryptoError;
use crate::crypto::X25519;
use crate::crypto::aesgcm_decrypt;
use crate::crypto::aesgcm_encrypt;
use crate::lt_2::HandShakeResponse;
use crate::lt_2::process_handshake;
use crate::lt_3::DecryptedL3CommandPacket;
use crate::lt_3::EncryptedL3CommandPacket;
use crate::lt_3::L3CmdId;
use crate::lt_3::L3ResultData;
//use crate::lt_3::L3ResultPacket;
use crate::lt_3::L3ResultStatus;

/// Any type of error which may occur for the remote party
#[derive(Debug, derive_more::Display, derive_more::Error)]
pub enum RemoteError {
    #[display("Error during decryption of the result")]
    Decryption(CryptoError),
    #[display("Error during encryption of a command")]
    Encryption(CryptoError),
    #[display("Handshake failed")]
    HandshakeFailed,
    #[display("Chip has received an invalid L3 command")]
    InvalidL3Cmd,
    #[display("Invalid public key in chip certificate")]
    InvalidPublicKey,
    #[display("Error during processing of L3 cmd")]
    L3CmdFailed,
    #[display("L3 response buffer overflow")]
    L3ResponseBufferOverflow,
    #[display("No secure session established")]
    NoSession,
    #[display("Request exceeded allowed max size")]
    RequestExceedsSize,
    #[display("The key in the requested slot does not exist")]
    InvalidKey,
    #[display("Insufficient user access privileges")]
    Unauthorized,
    #[display("Parsing L3 response failed: {_0}")]
    ParsingError(ParsingError),
}

impl From<ParsingError> for RemoteError {
    fn from(other: ParsingError) -> Self {
        Self::ParsingError(other)
    }
}

impl RemoteTropic01 {
    /// Start a remote secure session
    ///
    /// Arguments:
    /// - shipub: Secret host public key corresponding to slot `pkey_index`
    /// - shipriv: Secret host private key corresponding to slot `pkey_index`
    /// - ehpub: Ephemeral public key
    /// - ehpriv: Ephemeral private key
    pub fn remote_session_start<X: X25519>(
        &mut self,
        x25519: &X,
        shipub: X::PublicKey,
        shipriv: X::StaticSecret,
        ehpub: X::PublicKey,
        ehpriv: X::StaticSecret,
        stpub: X::PublicKey,
        pkey_index: u8,
        hdshk: HandShakeResponse<'_>,
    ) -> Result<(), RemoteError> {
        //let cert = self.get_info_cert()?;
        //let stpub = *cert.public_key().map_err(|_| Error::InvalidPublicKey)?;

        //let hdshk = self.handshake_req::<X>(ehpub, pkey_index)?;
        let etpub: [u8; 32] = hdshk
            .etpub
            .try_into()
            // Safety: This is safe since the field is verified in HandShakeResponse
            .expect("response to contain public key (32 bytes)");
        let ttauth: [u8; 16] = hdshk
            .ttauth
            .try_into()
            // Safety: This is safe since the field is verified in HandShakeResponse
            .expect("response to contain authentication tag (16 bytes)");

        let (kcmd, kres) = process_handshake(
            x25519,
            etpub.into(),
            ehpub,
            ehpriv,
            shipub,
            shipriv,
            stpub.into(),
            ttauth,
            pkey_index,
        )
        .map_err(|_| RemoteError::HandshakeFailed)?;

        self.session = Some(super::Session::new(kcmd, kres));

        Ok(())
    }

    fn encrypt_l3_cmd(
        &mut self,
        packet: DecryptedL3CommandPacket<'_>,
    ) -> Result<EncryptedL3CommandPacket<'_>, RemoteError> {
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| RemoteError::NoSession)?;
        self.l3_buf.clear();

        self.l3_buf
            .try_extend_from_slice(&[packet.id])
            // Safety: Expect is safe here since it is verified before that l3_buf has enough capacity, and l3_buf was just emptied.
            .expect("packet id to fit into buffer");
        for data in packet.data {
            self.l3_buf
                .try_extend_from_slice(data)
                // Safety: This is safe since ping and eddsa_sign methods verify that their raw data does not exceed L3_CMD_DATA_SIZE_MAX.
                .expect("packet msg to fit into buffer");
        }
        let len = self.l3_buf.len();

        let size = U16::try_from(len)
        // Safety: Expect is safe here since l3_buf capacity (L3_FRAME_MAX_SIZE) < U16::MAX.
        .expect("cmd len to be in u16 range");
        let tag = aesgcm_encrypt(&session.encrypt, &session.iv, b"", &mut self.l3_buf)
            .map_err(RemoteError::Encryption)?;

        let cmd = EncryptedL3CommandPacket {
            cmd_size: size,
            data: &self.l3_buf,
            tag,
        };

        Ok(cmd)
    }

    pub fn decrypt_l3_response<'a>(
        &mut self,
        //packet: L3ResultPacket<'_>,
        ciphertext: &'a mut [u8],
        tag: &mut [u8],
    ) -> Result<L3ResultData<'a>, RemoteError> {
        let session = self
            .session
            .as_mut()
            .ok_or_else(|| RemoteError::NoSession)?;

        // XXX l2 command not handle by remote
        //l2_send_encrypted_cmd(cmd, &mut self.l2_buf, &mut self.spi, &mut self.cs)?;
        //let _ = l2_receive_encrypted_cmd(
        //    &mut self.l2_buf,
        //    &mut self.l3_buf,
        //    &mut self.spi,
        //    &mut self.cs,
        //)?;
        // XXX

        // XXX l2 response processing must be done separately
        // Remove the tag and cmd_size from the l3_buf, leaving only the encrypted data.
        //
        // SAFETY: `drain` and `split_at_mut` are safe here because
        // `l2_receive_encrypted_cmd` validates `l3_buf` by parsing into
        // `L3ResultPacket``
        //debug_assert!(self.l3_buf.len() > L3_RES_SIZE_SIZE + L3_TAG_SIZE);
        //self.l3_buf.drain(0..L3_RES_SIZE_SIZE);
        //let l3_buf_len = self.l3_buf.len();
        //let (l3_buf, tag) = self.l3_buf.split_at_mut(l3_buf_len - L3_TAG_SIZE);

        aesgcm_decrypt(&session.decrypt, &session.iv, b"", tag, ciphertext)
            .map_err(RemoteError::Decryption)?;

        session.iv.wrapping_inc();

        let res = L3ResultData::from_bytes(ciphertext)?;

        match res.result {
            L3ResultStatus::Ok => (),
            L3ResultStatus::Fail => return Err(RemoteError::L3CmdFailed),
            L3ResultStatus::InvalidCmd => {
                return Err(RemoteError::InvalidL3Cmd);
            },
            L3ResultStatus::InvalidKey => return Err(RemoteError::InvalidKey),
            L3ResultStatus::Unauthorized => return Err(RemoteError::Unauthorized),
        }

        Ok(res)
    }

    pub fn ping_cmd(&mut self, data: &[u8]) -> Result<EncryptedL3CommandPacket<'_>, RemoteError> {
        if data.len() > L3_CMD_DATA_SIZE_MAX {
            return Err(RemoteError::RequestExceedsSize);
        }
        let data = [data];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::Ping as u8, &data[..]);
        let cmd_encrypted = self.encrypt_l3_cmd(cmd_raw)?;
        Ok(cmd_encrypted)
    }

    pub fn get_random_value_cmd(
        &mut self,
        n: u8,
    ) -> Result<EncryptedL3CommandPacket<'_>, RemoteError> {
        let data = [&[n][..]];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::RandomValueGet as u8, &data[..]);
        let cmd_encrypted = self.encrypt_l3_cmd(cmd_raw)?;
        Ok(cmd_encrypted)
    }
}
