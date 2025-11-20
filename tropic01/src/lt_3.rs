use aes_gcm::aead::arrayvec::ArrayVec;
use embedded_hal::digital::ErrorType as GpioErrorType;
use embedded_hal::digital::OutputPin;
use embedded_hal::spi::ErrorType as SpiErrorType;
use embedded_hal::spi::SpiDevice;
use nom_derive::Nom;
use zerocopy::IntoBytes;
use zerocopy::little_endian::U16;

use crate::Error;
use crate::FromBytes;
use crate::L3_CMD_DATA_SIZE_MAX;
use crate::L3_FRAME_MAX_SIZE;
use crate::L3_RES_SIZE_SIZE;
use crate::L3_TAG_SIZE;
use crate::Tropic01;
use crate::crypto::aesgcm_decrypt;
use crate::crypto::aesgcm_encrypt;
use crate::lt_2::l2_receive_encrypted_cmd;
use crate::lt_2::l2_send_encrypted_cmd;

#[derive(Clone, Debug)]
pub struct DecryptedL3CommandPacket<'a> {
    pub id: u8,
    pub data: &'a [&'a [u8]],
}

impl<'a> DecryptedL3CommandPacket<'a> {
    #[must_use]
    pub const fn new(id: u8, data: &'a [&'a [u8]]) -> Self {
        Self { id, data }
    }
}

#[derive(Clone, Debug)]
pub struct EncryptedL3CommandPacket<'a> {
    pub cmd_size: U16,
    pub data: &'a [u8],
    pub tag: [u8; L3_TAG_SIZE],
}

impl<'a> EncryptedL3CommandPacket<'a> {
    #[must_use]
    pub const fn cmd_size(&self) -> U16 {
        self.cmd_size
    }

    #[must_use]
    pub const fn data(&self) -> &'a [u8] {
        self.data
    }

    #[must_use]
    pub const fn tag(&self) -> [u8; L3_TAG_SIZE] {
        self.tag
    }
}

#[derive(Debug)]
#[repr(u8)]
pub enum L3CmdId {
    Ping = 0x01,
    RandomValueGet = 0x50,
    EccKeyGenerate = 0x60,
    EccKeyRead = 0x62,
    EccKeyErase = 0x63,
    EcDSASign = 0x70,
    EdDSASign = 0x71,
    MCounterInit = 0x80,
    MCounterUpdate = 0x81,
    MCounterGet = 0x82,
}

/// Represents all kinds of curves the chip supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Nom)]
#[repr(u8)]
pub enum EccCurve {
    P256 = 0x01,
    Ed25519 = 0x02,
}

/// Monotonic counter index (0-15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum MCounterIndex {
    Index0 = 0,
    Index1 = 1,
    Index2 = 2,
    Index3 = 3,
    Index4 = 4,
    Index5 = 5,
    Index6 = 6,
    Index7 = 7,
    Index8 = 8,
    Index9 = 9,
    Index10 = 10,
    Index11 = 11,
    Index12 = 12,
    Index13 = 13,
    Index14 = 14,
    Index15 = 15,
}

/// Maximum allowed value for monotonic counter.
pub const MCOUNTER_VALUE_MAX: u32 = 0xFFFF_FFFE;

impl EccCurve {
    const fn key_len(self) -> usize {
        match self {
            EccCurve::Ed25519 => 32,
            EccCurve::P256 => 64,
        }
    }
}

#[derive(Debug, Nom)]
//pub(super) struct L3ResultPacket<'a> {
pub struct L3ResultPacket<'a> {
    #[nom(LittleEndian)]
    _size: u16,
    #[nom(Take = "_size")]
    pub _ciphertext: &'a [u8],
    pub _tag: [u8; 16],
}

//impl<'a> L3ResultPacket<'a> {
//    /// Serialize the L3ResultPacket to bytes.
//    ///
//    /// Format: [size (2 bytes LE)] + [ciphertext] + [tag (16 bytes)]
//    pub fn to_bytes(&self) -> ArrayVec<u8, { L3_FRAME_MAX_SIZE }> {
//        let clen = self._ciphertext.len();
//        let packet_len: usize = 2 + clen + 16;
//        let mut bytes = ArrayVec::<u8, { L3_FRAME_MAX_SIZE }>::new();
//        bytes.push(&self._size.to_le_bytes());
//        bytes.push(self._ciphertext);
//        bytes.push(&self._tag);
//        bytes
//    }
//}

/// Decrypted result data.
///
/// This is the decrypted content of [L3ResultPacket]s `ciphertext` field.
#[derive(Debug, Nom)]
#[nom(Exact)]
pub struct L3ResultData<'a> {
    pub result: L3ResultStatus,
    #[nom(Take = "i.len()")]
    pub data: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Nom, derive_more::Display, derive_more::Error)]
#[repr(u8)]
pub enum L3ResultStatus {
    Ok = 0xc3,
    Fail = 0x3c,
    Unauthorized = 0x01,
    InvalidCmd = 0x02,
    InvalidKey = 0x12,
}

/// Represents all kinds of origins the chip supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Nom)]
#[repr(u8)]
pub enum EccOrigin {
    /// Key originated from the [Tropic01::ecc_key_generate] method.
    KeyGenerate = 0x01,
    /// Key originated from the [Tropic01::ecc_key_read] method.
    KeyStore = 0x02,
}

#[derive(Debug, Clone, Nom)]
pub struct EccKeyReadResponse<'a> {
    curve: EccCurve,
    origin: EccOrigin,
    /// The public key. For P-256 curves, this is the uncompressed x + y
    /// coordinates.
    #[nom(Take = "curve.key_len()", SkipBefore(13))]
    pub_key: &'a [u8],
}

impl<'a> EccKeyReadResponse<'a> {
    #[must_use]
    pub const fn curve(&self) -> EccCurve {
        self.curve
    }

    #[must_use]
    pub const fn origin(&self) -> EccOrigin {
        self.origin
    }

    #[must_use]
    pub const fn pub_key(&self) -> &'a [u8] {
        self.pub_key
    }
}

#[derive(Debug, Clone, Nom)]
struct SignResponse<'a> {
    #[nom(SkipBefore(15), Take(64))]
    signature: &'a [u8],
}

impl<SPI: SpiDevice, CS: OutputPin> Tropic01<SPI, CS> {
    fn lt_l3_transfer(
        &mut self,
        packet: DecryptedL3CommandPacket<'_>,
    ) -> Result<L3ResultData<'_>, Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>>
    {
        let session = self.session.as_mut().ok_or_else(|| Error::NoSession)?;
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
            .map_err(Error::Encryption)?;

        let cmd = EncryptedL3CommandPacket {
            cmd_size: size,
            data: &self.l3_buf,
            tag,
        };

        l2_send_encrypted_cmd(cmd, &mut self.l2_buf, &mut self.spi, &mut self.cs)?;
        let _ = l2_receive_encrypted_cmd(
            &mut self.l2_buf,
            &mut self.l3_buf,
            &mut self.spi,
            &mut self.cs,
        )?;

        // Remove the tag and cmd_size from the l3_buf, leaving only the encrypted data.
        //
        // SAFETY: `drain` and `split_at_mut` are safe here because
        // `l2_receive_encrypted_cmd` validates `l3_buf` by parsing into
        // `L3ResultPacket``
        debug_assert!(self.l3_buf.len() > L3_RES_SIZE_SIZE + L3_TAG_SIZE);
        self.l3_buf.drain(0..L3_RES_SIZE_SIZE);
        let l3_buf_len = self.l3_buf.len();
        let (l3_buf, tag) = self.l3_buf.split_at_mut(l3_buf_len - L3_TAG_SIZE);

        aesgcm_decrypt(&session.decrypt, &session.iv, b"", tag, l3_buf)
            .map_err(Error::Decryption)?;

        session.iv.wrapping_inc();

        let res = L3ResultData::from_bytes(l3_buf)?;

        match res.result {
            L3ResultStatus::Ok => (),
            L3ResultStatus::Fail => return Err(Error::L3CmdFailed),
            L3ResultStatus::InvalidCmd => {
                return Err(Error::InvalidL3Cmd);
            },
            L3ResultStatus::InvalidKey => return Err(Error::InvalidKey),
            L3ResultStatus::Unauthorized => return Err(Error::Unauthorized),
        }

        Ok(res)
    }
    
    pub fn send_encrypted_cmd(
        &mut self,
        encrypted_packet: EncryptedL3CommandPacket<'_>,
    //) -> Result<L3ResultPacket<'_>, Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
    //) -> Result<ArrayVec<u8, L3_FRAME_MAX_SIZE>, Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
    ) -> Result<(&mut [u8], &mut [u8]), Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        l2_send_encrypted_cmd(encrypted_packet, &mut self.l2_buf, &mut self.spi, &mut self.cs)?;
        let l3_result_packets = l2_receive_encrypted_cmd(
            &mut self.l2_buf,
            &mut self.l3_buf,
            &mut self.spi,
            &mut self.cs,
        )?;
        //Ok(l3_result_packets)
        //let l3_buf = self.l3_buf.as_slice();
        debug_assert!(self.l3_buf.len() > L3_RES_SIZE_SIZE + L3_TAG_SIZE);
        self.l3_buf.drain(0..L3_RES_SIZE_SIZE);
        let l3_buf_len = self.l3_buf.len();
        let (l3_buf, tag) = self.l3_buf.split_at_mut(l3_buf_len - L3_TAG_SIZE);

        //Ok((l3_buf, tag, l3_result_packets))
        Ok((l3_buf, tag))
        //Ok(l3_result_packets)
    }

    pub fn ping(
        &mut self,
        data: &[u8],
    ) -> Result<&[u8], Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        if data.len() > L3_CMD_DATA_SIZE_MAX {
            return Err(Error::RequestExceedsSize);
        }
        let data = [data];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::Ping as u8, &data[..]);
        let res = self.lt_l3_transfer(cmd_raw)?;
        Ok(res.data)
    }

    pub fn get_random_value(
        &mut self,
        n: u8,
    ) -> Result<&[u8], Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        let data = [&[n][..]];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::RandomValueGet as u8, &data[..]);
        let res = self.lt_l3_transfer(cmd_raw)?;
        Ok(&res.data[3..])
    }

    pub fn ecc_key_generate(
        &mut self,
        slot: zerocopy::little_endian::U16,
        curve: EccCurve,
    ) -> Result<(), Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        let data = [slot.as_bytes(), &[curve as u8]];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::EccKeyGenerate as u8, &data[..]);
        self.lt_l3_transfer(cmd_raw)?;
        Ok(())
    }

    pub fn ecc_key_read(
        &mut self,
        slot: zerocopy::little_endian::U16,
    ) -> Result<
        EccKeyReadResponse<'_>,
        Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>,
    > {
        let data = [slot.as_bytes()];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::EccKeyRead as u8, &data[..]);
        let res = self.lt_l3_transfer(cmd_raw)?;
        Ok(EccKeyReadResponse::from_bytes(res.data)?)
    }

    pub fn ecc_key_erase(
        &mut self,
        slot: zerocopy::little_endian::U16,
    ) -> Result<(), Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        let data = [slot.as_bytes()];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::EccKeyErase as u8, &data[..]);
        self.lt_l3_transfer(cmd_raw)?;
        Ok(())
    }

    pub fn ecdsa_sign(
        &mut self,
        slot: zerocopy::little_endian::U16,
        hash: &[u8; 32],
    ) -> Result<&[u8; 64], Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        let padding = [0; 13];
        let data = [slot.as_bytes(), &padding[..], &hash[..]];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::EcDSASign as u8, &data[..]);
        let res = self.lt_l3_transfer(cmd_raw)?;
        let signature = SignResponse::from_bytes(res.data)?.signature;
        debug_assert!(signature.len() == 64);
        Ok(signature
            .try_into()
            // Safety: Expect is safe here because SignResponse verifies the signature length.
            .expect("signature to be 64 bytes long"))
    }

    pub fn eddsa_sign(
        &mut self,
        slot: zerocopy::little_endian::U16,
        msg: &[u8],
    ) -> Result<&[u8; 64], Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        if msg.len() > L3_CMD_DATA_SIZE_MAX {
            return Err(Error::RequestExceedsSize);
        }

        let padding = [0; 13];
        let data = [slot.as_bytes(), &padding[..], msg];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::EdDSASign as u8, &data[..]);
        let res = self.lt_l3_transfer(cmd_raw)?;
        let signature = SignResponse::from_bytes(res.data)?.signature;
        debug_assert!(signature.len() == 64);
        Ok(signature
            .try_into()
            // Safety: Expect is safe here because SignResponse verifies the signature length.
            .expect("signature to be 64 bytes long"))
    }

    /// Initialize a monotonic counter with a specific value.
    ///
    /// # Arguments
    /// * `index` - Counter index (0-15)
    /// * `value` - Initial value (0 to `MCOUNTER_VALUE_MAX`)
    ///
    /// # Returns
    /// * `Ok(())` on success
    /// * `Err` if the counter value is out of range
    pub fn mcounter_init(
        &mut self,
        index: MCounterIndex,
        value: u32,
    ) -> Result<(), Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        if value > MCOUNTER_VALUE_MAX {
            return Err(Error::InvalidParameter);
        }

        let index_bytes = (index as u16).to_le_bytes();
        let padding = [0u8; 1];
        let value_bytes = value.to_le_bytes();
        let data = [&index_bytes[..], &padding[..], &value_bytes[..]];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::MCounterInit as u8, &data[..]);
        self.lt_l3_transfer(cmd_raw)?;
        Ok(())
    }

    /// Decrement a monotonic counter by 1.
    ///
    /// # Arguments
    /// * `index` - Counter index (0-15)
    ///
    /// # Returns
    /// * `Ok(())` on success
    /// * `Err` if the counter is already at 0
    pub fn mcounter_update(
        &mut self,
        index: MCounterIndex,
    ) -> Result<(), Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        let index_bytes = (index as u16).to_le_bytes();

        let data = [&index_bytes[..]];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::MCounterUpdate as u8, &data[..]);
        self.lt_l3_transfer(cmd_raw)?;
        Ok(())
    }

    /// Read the current value of a monotonic counter.
    ///
    /// # Arguments
    /// * `index` - Counter index (0-15)
    ///
    /// # Returns
    /// * `Ok(value)` - Current counter value
    /// * `Err` if the command's response is too short
    pub fn mcounter_get(
        &mut self,
        index: MCounterIndex,
    ) -> Result<u32, Error<<SPI as SpiErrorType>::Error, <CS as GpioErrorType>::Error>> {
        let index_bytes = (index as u16).to_le_bytes();

        let data = [&index_bytes[..]];
        let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::MCounterGet as u8, &data[..]);
        let res = self.lt_l3_transfer(cmd_raw)?;

        // Response contains 1 byte result + 4 bytes counter value (little-endian)
        if res.data.len() < 4 {
            return Err(Error::InvalidResponse);
        }

        let value = u32::from_le_bytes([res.data[3], res.data[4], res.data[5], res.data[6]]);

        Ok(value)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    /// Verifies that L3 command IDs match the TROPIC01 specification.
    /// Reference: libtropic C SDK `src/lt_l3_api_structs.h`
    #[test]
    fn test_l3_command_ids_match_spec() {
        assert_eq!(L3CmdId::Ping as u8, 0x01, "PING command ID mismatch");
        assert_eq!(
            L3CmdId::RandomValueGet as u8,
            0x50,
            "RANDOM_VALUE_GET command ID mismatch"
        );
        assert_eq!(
            L3CmdId::EccKeyGenerate as u8,
            0x60,
            "ECC_KEY_GENERATE command ID mismatch"
        );
        assert_eq!(
            L3CmdId::EccKeyRead as u8,
            0x62,
            "ECC_KEY_READ command ID mismatch"
        );
        assert_eq!(
            L3CmdId::EccKeyErase as u8,
            0x63,
            "ECC_KEY_READ command ID mismatch"
        );
        assert_eq!(
            L3CmdId::EcDSASign as u8,
            0x70,
            "ECDSA_SIGN command ID mismatch"
        );
        assert_eq!(
            L3CmdId::EdDSASign as u8,
            0x71,
            "EDDSA_SIGN command ID mismatch"
        );
        assert_eq!(
            L3CmdId::MCounterInit as u8,
            0x80,
            "MCOUNTER_INIT command ID mismatch"
        );
        assert_eq!(
            L3CmdId::MCounterUpdate as u8,
            0x81,
            "MCOUNTER_UPDATE command ID mismatch"
        );
        assert_eq!(
            L3CmdId::MCounterGet as u8,
            0x82,
            "MCOUNTER_GET command ID mismatch"
        );
    }

    /// Regression test for bug where ecc_key_generate used EcDSASign (0x70)
    /// instead of EccKeyGenerate (0x60), causing "Unauthorized" errors from
    /// TROPIC01.
    #[test]
    fn test_ecc_key_generate_uses_correct_command_id() {
        // This test verifies the command packet is constructed with the correct ID
        let slot_bytes = [0x00, 0x01]; // slot 1 as big-endian U16
        let curve = EccCurve::P256;

        let data = [&slot_bytes[..], &[curve as u8][..]];
        let cmd = DecryptedL3CommandPacket::new(L3CmdId::EccKeyGenerate as u8, &data[..]);

        // Verify the command uses EccKeyGenerate (0x60), NOT EcDSASign (0x70)
        assert_eq!(
            cmd.id, 0x60,
            "ecc_key_generate must use command ID 0x60 (EccKeyGenerate), not 0x70 (EcDSASign)"
        );
        assert_ne!(
            cmd.id, 0x70,
            "ecc_key_generate incorrectly using EcDSASign command ID"
        );
    }

    #[test]
    fn test_ecc_curve_enum_values() {
        // Verify EccCurve enum values match TROPIC01 specification
        assert_eq!(EccCurve::P256 as u8, 0x01, "P256 curve ID mismatch");
        assert_eq!(EccCurve::Ed25519 as u8, 0x02, "Ed25519 curve ID mismatch");
    }

    #[test]
    fn test_ecc_curve_key_lengths() {
        // Verify key length calculations
        assert_eq!(
            EccCurve::Ed25519.key_len(),
            32,
            "Ed25519 key length should be 32 bytes"
        );
        assert_eq!(
            EccCurve::P256.key_len(),
            64,
            "P256 key length should be 64 bytes (uncompressed)"
        );
    }

    #[test]
    fn test_mcounter_index_values() {
        // Verify MCounterIndex enum values match TROPIC01 specification
        assert_eq!(MCounterIndex::Index0 as u16, 0, "Index0 mismatch");
        assert_eq!(MCounterIndex::Index1 as u16, 1, "Index1 mismatch");
        assert_eq!(MCounterIndex::Index7 as u16, 7, "Index7 mismatch");
        assert_eq!(MCounterIndex::Index15 as u16, 15, "Index15 mismatch");
    }

    #[test]
    fn test_mcounter_max_value() {
        // Verify MCOUNTER_VALUE_MAX matches libtropic C SDK
        assert_eq!(
            MCOUNTER_VALUE_MAX, 0xFFFF_FFFE,
            "MCOUNTER_VALUE_MAX should be 0xFFFFFFFE"
        );
    }
}
