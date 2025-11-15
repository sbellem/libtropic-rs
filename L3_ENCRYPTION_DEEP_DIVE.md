# L3 Encryption/Decryption Deep Dive

## Overview

L3 (Layer 3) provides **encrypted** communication with TROPIC01 after a Noise protocol handshake establishes a secure session. All cryptographic operations (signing, key generation, random values, etc.) happen at this layer.

**Key Distinction**:
- **L2** (Layer 2): Unencrypted bootstrap/maintenance (chip info, firmware updates, handshake negotiation)
- **L3** (Layer 3): Encrypted commands using AES-256-GCM after session establishment

---

## Session Establishment: Noise Protocol

### Protocol: `Noise_KK1_25519_AESGCM_SHA256`

TROPIC01 uses a **variant of Noise KK pattern** for session establishment:

```rust
const PROTOCOL_NAME: &[u8; 32] = b"Noise_KK1_25519_AESGCM_SHA256\x00\x00\x00";
```

**Components**:
- **KK**: Both parties know each other's static public keys (pre-shared)
- **X25519**: Elliptic Curve Diffie-Hellman for key agreement
- **AES-GCM**: Authenticated encryption for session
- **SHA256**: Hash function for key derivation

### Key Derivation (HKDF Chain)

The handshake performs **3 Diffie-Hellman exchanges** and derives session keys:

```rust
// Step 1: Ephemeral Host ↔ Ephemeral TROPIC
// ck = HKDF(PROTOCOL_NAME, X25519(EHPRIV, ETPUB), 1)
let shared_secret = x25519.diffie_hellman(&ehpriv, &etpub);
let (output_1, _) = hkdf(PROTOCOL_NAME.into(), shared_secret.as_ref());

// Step 2: Static Host Pairing Key ↔ Ephemeral TROPIC  
// ck = HKDF(ck, X25519(SHiPRIV, ETPUB), 1)
let shared_secret = x25519.diffie_hellman(&shipriv, &etpub);
let (output_1, _) = hkdf((&output_1).into(), shared_secret.as_ref());

// Step 3: Ephemeral Host ↔ Static TROPIC (from cert)
// ck, kAUTH = HKDF(ck, X25519(EHPRIV, STPUB), 2)
let shared_secret = x25519.diffie_hellman(&ehpriv, &stpub);
let (output_1, kauth) = hkdf((&output_1).into(), shared_secret.as_ref());

// Final: Derive session keys
// (KCMD, KRES) = HKDF(ck, "", 2)
let (kcmd, kres) = hkdf((&output_1).into(), b"");
```

**Keys**:
- **EHPRIV/EHPUB**: Ephemeral host keypair (generated per session)
- **SHiPRIV/SHiPUB**: Static host pairing key (slot 0 in TROPIC, compiled into SDK)
- **ETPUB**: Ephemeral TROPIC public key (received during handshake)
- **STPUB**: Static TROPIC public key (from X.509 certificate chain)

**Session Keys**:
- **KCMD**: 32 bytes - Encrypts commands (host → TROPIC)
- **KRES**: 32 bytes - Encrypts results (TROPIC → host)
- **kAUTH**: 32 bytes - Used to verify handshake completion

### Handshake Authentication

TROPIC sends a `TTAUTH` tag to prove it computed the same session keys:

```rust
// Empty message encrypted with kAUTH and hash as AAD
// If decryption succeeds, handshake is valid
aesgcm_decrypt(
    &Aes256GcmKey(kauth),
    &Nonce::default(),  // IV = 0 for auth
    &hash,              // AAD = transcript hash
    &ttauth,            // 16-byte tag from TROPIC
    &mut [],            // Empty plaintext
)?;
```

This ensures both parties derived identical keys from the handshake.

---

## Session State

After successful handshake, a `Session` struct holds encryption state:

```rust
#[derive(Zeroize)]
struct Session {
    iv: Nonce,              // 12-byte IV, counter-based
    encrypt: Aes256GcmKey,  // KCMD (host encrypts commands)
    decrypt: Aes256GcmKey,  // KRES (host decrypts results)
}
```

**Important**: The same session keys are used for the entire session. **Only the IV changes** after each command/result exchange.

---

## L3 Packet Encryption (Commands: Host → TROPIC)

### Structure of Encrypted L3 Command

```
┌──────────────┬────────────────────────┬──────────────┐
│  CMD_SIZE    │   ENCRYPTED_DATA       │    TAG       │
│  (2 bytes)   │   (variable length)    │  (16 bytes)  │
└──────────────┴────────────────────────┴──────────────┘
```

**Before Encryption**:
```
┌──────────┬────────────────┐
│  CMD_ID  │  COMMAND_DATA  │
│ (1 byte) │  (variable)    │
└──────────┴────────────────┘
```

### Encryption Process

From `lt_l3_transfer()` in `lt_3.rs`:

```rust
// 1. Build plaintext packet: [cmd_id, ...data]
self.l3_buf.clear();
self.l3_buf.extend_from_slice(&[packet.id]);  // CMD_ID
for data in packet.data {
    self.l3_buf.extend_from_slice(data);       // COMMAND_DATA
}
let len = self.l3_buf.len();

// 2. Encrypt in-place with AES-256-GCM
let tag = aesgcm_encrypt(
    &session.encrypt,  // KCMD key
    &session.iv,       // Current IV (counter)
    b"",               // AAD = empty (no additional data)
    &mut self.l3_buf   // Plaintext → Ciphertext (in-place)
).map_err(Error::Encryption)?;

// 3. Construct final packet
let cmd = EncryptedL3CommandPacket {
    cmd_size: U16::from(len),  // Big-endian length
    data: &self.l3_buf,        // Ciphertext
    tag,                       // 16-byte authentication tag
};

// 4. Send via L2
l2_send_encrypted_cmd(cmd, &mut self.l2_buf, &mut self.spi, &mut self.cs)?;
```

### AES-GCM Parameters

From `crypto.rs`:

```rust
pub(super) fn aesgcm_encrypt(
    key: &Aes256GcmKey,      // 32-byte session key (KCMD)
    nonce: &Nonce,            // 12-byte IV (counter)
    aad: &[u8],               // Additional authenticated data (EMPTY for L3)
    buf: &mut ArrayVec<u8, L3_FRAME_MAX_SIZE>,  // Plaintext/Ciphertext buffer
) -> Result<[u8; 16], CryptoError> {
    let nonce = nonce.as_ref().into();
    let key: &Key<Aes256Gcm> = key.as_ref().into();
    let mut cipher = Aes256Gcm::new(key);

    // Encrypt in-place, return detached 16-byte tag
    let tag = cipher
        .encrypt_in_place_detached(nonce, aad, buf)
        .map_err(CryptoError::Encryption)?;
    Ok(tag.into())
}
```

**Key Details**:
- **Algorithm**: AES-256-GCM (Galois/Counter Mode)
- **Key**: 256-bit (32 bytes) from HKDF
- **IV (Nonce)**: 96-bit (12 bytes), **incremented after each command**
- **AAD**: Empty (`b""`) - no additional authenticated data
- **Tag**: 128-bit (16 bytes) - authentication tag
- **Mode**: Encrypt-then-MAC (AES-GCM is AEAD)

---

## L3 Packet Decryption (Results: TROPIC → Host)

### Structure of Encrypted L3 Result

```
┌──────────────┬────────────────────────┬──────────────┐
│  RES_SIZE    │   ENCRYPTED_DATA       │    TAG       │
│  (2 bytes)   │   (variable length)    │  (16 bytes)  │
└──────────────┴────────────────────────┴──────────────┘
```

**After Decryption**:
```
┌───────────┬─────────────────┐
│  RESULT   │  RESULT_DATA    │
│ (1 byte)  │   (variable)    │
└───────────┴─────────────────┘

RESULT status codes:
  0x00 = Ok
  0x01 = Fail
  0x02 = InvalidCmd
  0x03 = InvalidKey
  0x04 = Unauthorized
```

### Decryption Process

From `lt_l3_transfer()` in `lt_3.rs`:

```rust
// 1. Receive encrypted result via L2
let _ = l2_receive_encrypted_cmd(
    &mut self.l2_buf,
    &mut self.l3_buf,   // Stores: [res_size(2), ciphertext, tag(16)]
    &mut self.spi,
    &mut self.cs,
)?;

// 2. Strip res_size (first 2 bytes)
self.l3_buf.drain(0..L3_RES_SIZE_SIZE);  // Now: [ciphertext, tag(16)]

// 3. Split ciphertext from tag
let l3_buf_len = self.l3_buf.len();
let (l3_buf, tag) = self.l3_buf.split_at_mut(l3_buf_len - L3_TAG_SIZE);

// 4. Decrypt in-place with AES-256-GCM
aesgcm_decrypt(
    &session.decrypt,  // KRES key
    &session.iv,       // Same IV as encryption
    b"",               // AAD = empty
    tag,               // 16-byte authentication tag
    l3_buf             // Ciphertext → Plaintext (in-place)
).map_err(Error::Decryption)?;

// 5. Increment IV for next command
session.iv.wrapping_inc();

// 6. Parse result
let res = L3ResultData::from_bytes(l3_buf)?;  // [result_status, ...data]
```

### AES-GCM Decryption

From `crypto.rs`:

```rust
pub(super) fn aesgcm_decrypt(
    key: &Aes256GcmKey,      // 32-byte session key (KRES)
    nonce: &Nonce,            // 12-byte IV (counter)
    aad: &[u8],               // Additional authenticated data (EMPTY)
    tag: &[u8],               // 16-byte authentication tag
    buf: &mut [u8],           // Ciphertext/Plaintext buffer
) -> Result<(), CryptoError> {
    let nonce = nonce.as_ref().into();
    let key: &Key<Aes256Gcm> = key.as_ref().into();
    let mut cipher = Aes256Gcm::new(key);
    let tag = tag.into();
    
    // Decrypt in-place, verify tag
    cipher
        .decrypt_in_place_detached(nonce, aad, buf, tag)
        .map_err(CryptoError::Decryption)
}
```

**Authentication**: If the tag doesn't match, decryption fails with `CryptoError::Decryption`. This means:
- Ciphertext was tampered with
- Wrong session keys
- IV mismatch (desync)
- Attacker replay attack

---

## IV (Nonce) Management

### Nonce Structure

```rust
#[derive(Default, Zeroize)]
pub struct Nonce(u128);  // 12 bytes stored as u128 (4 bytes zero-padded)

impl Nonce {
    pub fn wrapping_inc(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }
    
    pub fn as_ref(&self) -> &[u8; 12] {
        // Returns first 12 bytes as big-endian
    }
}
```

### IV Lifecycle

```
Session Start:  IV = 0x000000000000000000000000
After Cmd 1:    IV = 0x000000000000000000000001
After Cmd 2:    IV = 0x000000000000000000000002
...
After Cmd 256:  IV = 0x000000000000000000000100
```

**Critical**: The **same IV** is used for both:
1. Encrypting the command (host → TROPIC)
2. Decrypting the result (TROPIC → host)

Then it's incremented **once** after the command/result exchange completes.

### IV Synchronization

Both host and TROPIC **must** keep IV synchronized:
- If host loses sync (e.g., retried command), next decrypt fails
- If TROPIC restarts session, `NoSession` error returned
- **Session is stateful** - cannot skip commands

---

## Security Properties

### AES-256-GCM Guarantees

1. **Confidentiality**: Ciphertext reveals nothing about plaintext
2. **Authenticity**: Tag proves message came from holder of session key
3. **Integrity**: Any bit flip detected by tag verification
4. **AEAD**: Authenticated Encryption with Associated Data (even with empty AAD)

### Noise Protocol Guarantees

1. **Forward Secrecy**: Ephemeral keys (EHPRIV/ETPUB) destroyed after session
2. **Mutual Authentication**: Both parties prove knowledge of static keys
3. **Key Confirmation**: TTAUTH proves TROPIC derived correct keys
4. **Replay Protection**: IV counter prevents replay attacks

### What's NOT Protected

1. **Command/Result Sizes**: Lengths visible in L2 frames (metadata leak)
2. **Command Timing**: Timing side-channels possible
3. **Session Existence**: Observer knows when session is active
4. **IV Values**: Counter-based, predictable (but safe with unique keys)

---

## Example: Ping Command

### Plaintext Command
```
CMD_ID: 0x10 (Ping)
DATA:   [0x48, 0x65, 0x6c, 0x6c, 0x6f]  // "Hello"
```

### Encryption Process
```rust
// Build plaintext
l3_buf = [0x10, 0x48, 0x65, 0x6c, 0x6c, 0x6f]  // 6 bytes

// Encrypt with AES-256-GCM
tag = aesgcm_encrypt(
    key=KCMD,              // From handshake
    nonce=IV(0),           // Assuming first command
    aad=b"",
    buf=l3_buf             // Becomes ciphertext in-place
)

// After encryption
l3_buf = [0xA3, 0x7F, 0x2E, 0x9B, 0xC1, 0x44]  // Example ciphertext
tag = [0x8E, 0x5A, ..., 0x3F]                   // 16 bytes
```

### Wire Format (L3 Packet)
```
[0x00, 0x06]  // CMD_SIZE = 6 (big-endian)
[0xA3, 0x7F, 0x2E, 0x9B, 0xC1, 0x44]  // Encrypted data
[0x8E, 0x5A, ..., 0x3F]               // 16-byte tag
Total: 24 bytes
```

### Decryption of Result
```rust
// Received from TROPIC
l3_buf = [0x00, 0x06,  // RES_SIZE
          0x5D, 0x82, 0x4A, 0x91, 0x3E, 0x77,  // Encrypted
          0x9A, 0x2C, ..., 0x61]               // Tag (16 bytes)

// Strip size
l3_buf = [0x5D, 0x82, 0x4A, 0x91, 0x3E, 0x77, 0x9A, 0x2C, ..., 0x61]

// Split ciphertext and tag
ciphertext = [0x5D, 0x82, 0x4A, 0x91, 0x3E, 0x77]
tag = [0x9A, 0x2C, ..., 0x61]

// Decrypt
aesgcm_decrypt(
    key=KRES,
    nonce=IV(0),           // Same IV as command
    aad=b"",
    tag=tag,
    buf=ciphertext         // Becomes plaintext in-place
)

// After decryption
plaintext = [0x00, 0x48, 0x65, 0x6c, 0x6c, 0x6f]
//           [OK,   H,    e,    l,    l,    o]

// Increment IV
IV = 1
```

---

## Relation to zkVM Attestation

### Why Understanding L3 Encryption Matters for zkVM

The **zkVM attestation proof** must replay the entire session inside the prover:

1. **Verify Noise Handshake**:
   - Perform 3 x X25519 DHs
   - Derive KCMD/KRES via HKDF chain
   - Verify TTAUTH tag

2. **Decrypt L3 Responses**:
   - Use KRES to decrypt each result
   - Verify AES-GCM tags (proves authenticity)
   - Extract result data (e.g., random bytes, signature)

3. **Prove Without Revealing**:
   - zkVM proves decryption succeeded (tag valid)
   - Without revealing KCMD/KRES (private witness)
   - Verifier only sees: "Session with cert X produced value Y"

### Cryptographic Primitives Needed in zkVM Guest

To implement the MVP proof system, the zkVM guest needs:

```rust
// Inside SP1 RISC-V guest (methods/guest/src/main.rs)

// 1. X25519 Diffie-Hellman
fn diffie_hellman(priv: [u8; 32], pub: [u8; 32]) -> [u8; 32];

// 2. HKDF (HMAC-SHA256 based)
fn hkdf(ck: &[u8], input: &[u8]) -> ([u8; 33], [u8; 32]);

// 3. AES-256-GCM Decryption
fn aesgcm_decrypt(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    tag: &[u8; 16],
    ciphertext: &mut [u8]
) -> Result<(), CryptoError>;

// 4. X.509 Certificate Parsing
fn verify_cert_chain(certs: &[&[u8]], root_ca: &[u8]) -> Result<[u8; 32], Error>;

// 5. SHA-256
fn sha256(data: &[u8]) -> [u8; 32];
```

**Current Status**: These are **stubbed** in the MVP. Production requires:
- Adding crypto crates to zkVM guest dependencies
- Ensuring RISC-V compatibility (some crates need `no_std`)
- Handling performance (zkVM is ~1000x slower than native)

---

## Implementation Files Reference

| File | Purpose | Key Functions |
|------|---------|---------------|
| `tropic01/src/lt_3.rs` | L3 command/result encryption | `lt_l3_transfer()` |
| `tropic01/src/lt_2.rs` | Noise handshake, L2 frames | `process_handshake()` |
| `tropic01/src/crypto.rs` | AES-GCM, HKDF primitives | `aesgcm_encrypt()`, `aesgcm_decrypt()`, `hkdf()` |
| `tropic01/src/lib.rs` | Session struct, Nonce management | `Session`, `Nonce::wrapping_inc()` |

---

## Common Pitfalls

1. **Mixing L2/L3 APIs**: After handshake, **only L3 commands** work. L2 frames return `NoSession`.

2. **Forgetting IV Increment**: If you manually call `lt_l3_transfer()` and don't increment IV, next decrypt fails.

3. **Empty AAD Assumption**: libtropic uses empty AAD. Custom implementations must match this.

4. **Tag Size**: Always 16 bytes (128-bit). Some AES-GCM implementations allow shorter tags - TROPIC01 doesn't.

5. **Session Lifetime**: Sessions are **not persistent**. If chip resets, you must handshake again.

6. **Key Confusion**: `session.encrypt` = KCMD (host encrypts commands), `session.decrypt` = KRES (host decrypts results). Don't swap them!

---

## Further Reading

- **Noise Protocol Spec**: https://noiseprotocol.org/noise.html (see KK pattern)
- **AES-GCM RFC**: RFC 5116 (AEAD interface)
- **TROPIC01 Datasheet**: Section 7.4 "Secure Channel Protocol"
- **libtropic C SDK**: `src/lt_l3.c` for reference implementation
- **zkVM Attestation Design**: `ZKVM_REMOTE_ATTESTATION.md` for how this fits into remote verification

---

## Summary

**L3 encryption provides end-to-end confidentiality and authenticity** for all crypto operations with TROPIC01:

1. **Noise KK1 handshake** → Derive KCMD/KRES session keys
2. **AES-256-GCM** encrypts commands (host→chip) and results (chip→host)
3. **Counter-based IV** prevents replay attacks
4. **Detached tags** ensure integrity and authenticity
5. **Empty AAD** simplifies protocol (no metadata in auth tag)

For **remote attestation**, the zkVM must prove this entire flow occurred correctly without revealing session keys, making the encrypted session transcript a **zero-knowledge proof of genuine TROPIC01 interaction**.
