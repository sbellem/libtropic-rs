# MCU as SPI Relay: Deep Dive

## Architecture Overview

In this architecture, the **MCU acts as a transparent bridge** between a remote user and TROPIC01:

```
Remote User              MCU (SPI Relay)           TROPIC01
    |                           |                       |
    |-- L2/L3 Frame Data ------>|                       |
    |                           |-- SPI Transaction --->|
    |                           |<-- SPI Response ------|
    |<-- Frame Response Data ---|                       |
```

**Key Properties**:
- ✅ Remote user performs **all cryptography** (handshake, encryption/decryption)
- ✅ MCU **never sees session keys** (KCMD/KRES)
- ✅ MCU **never sees plaintext** L3 commands/results
- ✅ MCU only handles **raw SPI transactions** and **status polling**
- ⚠️ MCU still sees **encrypted data** (size, timing metadata leaks)
- ⚠️ Requires **network link** between remote user and MCU

---

## Protocol Stack Responsibilities

### What Remote User Handles

**Full L3 Layer (Encrypted Commands)**:
- Session establishment (Noise handshake)
- Key derivation (HKDF chain → KCMD/KRES)
- Command encryption (AES-256-GCM)
- Result decryption (AES-256-GCM)
- IV management (counter increment)
- Session state maintenance

**Full L2 Layer (Framing)**:
- Frame construction (`L2RequestFrame`)
- CRC-16 calculation
- Frame parsing (`L2ResponseFrame`)
- CRC-16 verification
- Multi-chunk handling (L3 packets > 252 bytes)
- Response status interpretation

### What MCU Relay Handles

**L1 Layer (Physical SPI) Only**:
- SPI transactions (CS pin control, clock, MOSI/MISO)
- Chip status polling (ready/alarm/start bits)
- Retry logic with delays (25ms between attempts)
- Raw byte transfer (no interpretation)

**Minimal L2 Awareness** (optional optimization):
- Detect `NoSession` or `CrcErr` status codes
- Allow retry at L2 level without remote round-trip

---

## L1 Protocol Details (What MCU Must Implement)

### SPI Transaction Basics

**Parameters**:
- **Clock Speed**: 5 MHz (recommended)
- **Mode**: SPI Mode 0 (CPOL=0, CPHA=0)
- **Bit Order**: MSB first
- **CS Pin**: Active low (optional if SPI bus handles it)

### L1 Transfer Primitive

```rust
fn l1_transfer(l2_buf: &mut [u8]) -> Result<()> {
    // 1. Assert CS (chip select) low
    cs.set_low()?;
    
    // 2. Perform full-duplex SPI transaction
    //    - Send l2_buf contents on MOSI
    //    - Receive response on MISO into same buffer
    spi.transfer_in_place(l2_buf)?;
    
    // 3. De-assert CS high
    cs.set_high()?;
    
    Ok(())
}
```

**Buffer Size**: 257 bytes (`L2_MAX_FRAME_SIZE + 1`)
- Byte 0: Chip Status (returned by TROPIC)
- Bytes 1-256: L2 Frame data

### Chip Status Byte

After every SPI transaction, byte 0 contains chip status:

```
Bit 0 (READY):  1 = Chip ready to accept/send data
Bit 1 (ALARM):  1 = Chip in alarm mode (error state)
Bit 2 (START):  1 = Chip startup in progress
Bits 3-7:       Reserved
```

**Example**:
```
0x01 = 0b00000001 → Ready, no alarm
0x02 = 0b00000010 → Alarm mode (error!)
0x00 = 0b00000000 → Busy (not ready)
```

### L1 Write Operation

**Purpose**: Send L2 frame to TROPIC01

```rust
fn l1_write(l2_buf: &mut [u8]) -> Result<()> {
    for attempt in 0..50 {  // L1_READ_MAX_TRIES
        l1_transfer(l2_buf)?;
        
        let chip_status = parse_chip_status(l2_buf[0]);
        
        if chip_status.alarm {
            return Err(Error::AlarmMode);
        }
        
        if chip_status.ready {
            return Ok(());  // Write accepted
        }
        
        // Chip busy, wait and retry
        delay_ms(25)?;
    }
    
    Err(Error::ChipBusy)
}
```

**What MCU Does**:
1. Receives pre-formatted L2 frame from remote user
2. Copies to SPI buffer (`l2_buf`)
3. Repeatedly sends via SPI until chip status shows `ready`
4. Returns success/failure to remote user

### L1 Read Operation

**Purpose**: Read L2 response frame from TROPIC01

```rust
const L2_CMD_ID_GET_RESPONSE: u8 = 0xaa;

fn l1_read(l2_buf: &mut [u8]) -> Result<()> {
    for attempt in 0..50 {
        l2_buf.fill(0);
        l2_buf[0] = L2_CMD_ID_GET_RESPONSE;  // Special command
        l2_buf[1] = 128;  // L2_CMD_REQ_LEN
        
        l1_transfer(l2_buf)?;
        
        let chip_status = parse_chip_status(l2_buf[0]);
        
        if chip_status.alarm {
            return Err(Error::AlarmMode);
        }
        
        // Check byte 1 (response status)
        if chip_status.ready && l2_buf[1] != 0xff {
            return Ok(());  // Valid response available
        }
        
        // No response yet, wait and retry
        delay_ms(25)?;
    }
    
    Err(Error::ChipBusy)
}
```

**Response Status Codes** (byte 1):
```
0xff = NO_RESP    → No response available yet
0x01 = REQ_OK     → Request acknowledged
0x02 = RES_OK     → Final response ready
0x03 = REQ_CONT   → Request continues (multi-chunk)
0x04 = RES_CONT   → Response continues (multi-chunk)
0x7a = NO_SESSION → No secure session established
0x7b = TAG_ERR    → AES-GCM tag verification failed
0x7c = CRC_ERR    → CRC-16 checksum invalid
```

---

## L2 Frame Format (Remote User Constructs/Parses)

### L2 Request Frame (Host → TROPIC)

```
┌────────┬────────┬──────────────────┬──────────┐
│ REQ_ID │  LEN   │      DATA        │   CRC    │
│ (1B)   │ (1B)   │   (0-252 bytes)  │  (2B BE) │
└────────┴────────┴──────────────────┴──────────┘
```

**Request IDs**:
```
0x01 = GET_INFO         → Chip info, certificates
0x02 = HANDSHAKE_REQ    → Noise handshake
0x04 = ENCRYPTED_CMD_REQ → L3 encrypted command (multi-chunk)
0x10 = RESEND_REQ       → Request chip to resend last response
0x20 = SLEEP_REQ        → Put chip to sleep
0xa2 = GET_LOG          → Retrieve logs
0xb3 = STARTUP_REQ      → Startup command
```

**CRC-16 Calculation**:
```rust
fn calculate_crc(req_id: u8, len: u8, data: &[u8]) -> u16 {
    let mut crc = Crc16::new();
    crc.update(&[req_id]);
    crc.update(&[len]);
    crc.update(data);
    crc.get()  // Returns u16
}
```

### L2 Response Frame (TROPIC → Host)

```
┌────────────┬────────────┬────────┬──────────────────┬──────────┐
│ CHIP_STATUS│ RESP_STATUS│  LEN   │      DATA        │   CRC    │
│    (1B)    │    (1B)    │ (1B)   │   (0-252 bytes)  │  (2B BE) │
└────────────┴────────────┴────────┴──────────────────┴──────────┘
```

**Note**: CHIP_STATUS is actually returned in byte 0 of every SPI transaction, so response frame in buffer starts at byte 1.

---

## Remote User ↔ MCU Relay Protocol

### Protocol Design Considerations

The MCU relay needs a simple protocol to:
1. Receive L2 frames from remote user
2. Forward via SPI to TROPIC01
3. Receive L2 responses from TROPIC01
4. Forward back to remote user

### Option A: Raw Frame Forwarding

**Simple binary protocol over UART/USB/TCP**:

```
Message Type | Length | Payload
   (1 byte)  | (2B BE)| (variable)

Types:
  0x01 = L2_WRITE_REQ   → Remote sends L2 frame to TROPIC
  0x02 = L2_WRITE_RESP  → MCU confirms write status
  0x03 = L2_READ_REQ    → Remote requests L2 response
  0x04 = L2_READ_RESP   → MCU sends L2 frame from TROPIC
  0xFF = ERROR          → Error occurred
```

**L2_WRITE_REQ** (Remote → MCU):
```
┌──────┬────────┬──────────────────┐
│ 0x01 │  LEN   │  L2 FRAME DATA   │
│      │ (2B)   │  (LEN bytes)     │
└──────┴────────┴──────────────────┘
```

**L2_WRITE_RESP** (MCU → Remote):
```
┌──────┬────────┬────────┐
│ 0x02 │  0x01  │ STATUS │
│      │        │ (1B)   │
└──────┴────────┴────────┘

STATUS:
  0x00 = Success
  0x01 = Chip busy (timeout)
  0x02 = Alarm mode
  0x03 = SPI error
```

**L2_READ_REQ** (Remote → MCU):
```
┌──────┬────────┐
│ 0x03 │  0x00  │
└──────┴────────┘
```

**L2_READ_RESP** (MCU → Remote):
```
┌──────┬────────┬──────────────────┐
│ 0x04 │  LEN   │  L2 FRAME DATA   │
│      │ (2B)   │  (LEN bytes)     │
└──────┴────────┴──────────────────┘
```

### Option B: Command-Based Protocol

**Text-based for easier debugging** (like AT commands):

```
Remote → MCU:
  WRITE <hex-encoded L2 frame>\r\n
  READ\r\n
  STATUS\r\n

MCU → Remote:
  OK\r\n
  DATA <hex-encoded L2 frame>\r\n
  ERROR <code>\r\n
  READY\r\n
  BUSY\r\n
  ALARM\r\n
```

**Example Exchange**:
```
Remote: WRITE 020221ABCD...CRC\r\n
MCU:    OK\r\n

Remote: READ\r\n
MCU:    DATA 010200AABB...CRC\r\n
```

---

## Example: Remote Handshake Flow

### Step 1: Remote User Prepares Handshake

```rust
// Remote user (has shipriv from slot 0)
let ehpriv = generate_ephemeral_key();
let ehpub = derive_public_key(&ehpriv);
let pkey_index = 0;

// Build L2 handshake frame
let data = [ehpub.as_bytes(), &[pkey_index]];  // 32 + 1 = 33 bytes
let frame = build_l2_frame(
    req_id: 0x02,  // HANDSHAKE_REQ
    data: &data
);

// Frame structure:
// [0x02, 0x21, ...ehpub(32 bytes)..., 0x00, ...crc(2 bytes)...]
```

### Step 2: Send to MCU Relay

```
Remote → MCU:  L2_WRITE_REQ | 0x0025 | [handshake frame]
MCU → Remote:  L2_WRITE_RESP | 0x0001 | 0x00 (success)
```

**MCU does**:
```rust
fn handle_l2_write(frame_data: &[u8]) -> Result<()> {
    let mut l2_buf = [0u8; 257];
    l2_buf[1..frame_data.len()+1].copy_from_slice(frame_data);
    
    l1_write(&mut l2_buf)?;  // Blocks until chip ready
    
    Ok(())
}
```

### Step 3: Read Response

```
Remote → MCU:  L2_READ_REQ
MCU → Remote:  L2_READ_RESP | 0x0034 | [...response frame...]
```

**MCU does**:
```rust
fn handle_l2_read() -> Result<Vec<u8>> {
    let mut l2_buf = [0u8; 257];
    
    l1_read(&mut l2_buf)?;  // Blocks until response ready
    
    // Parse response frame length
    let resp_len = l2_buf[2] as usize;  // LEN field
    let frame_len = 1 + 1 + resp_len + 2;  // status + len + data + crc
    
    Ok(l2_buf[1..1+frame_len].to_vec())
}
```

### Step 4: Remote User Processes Response

```rust
// Parse L2 response frame
let response = parse_l2_response(&frame_data)?;

// Extract handshake response (etpub + ttauth)
let etpub = &response.data[0..32];
let ttauth = &response.data[32..48];

// Perform Noise handshake computation
let (kcmd, kres) = process_handshake(
    ehpriv, ehpub,
    shipriv, shipub,
    stpub, etpub,
    ttauth, pkey_index
)?;

// Store session keys locally (remote user only!)
session.encrypt = kcmd;
session.decrypt = kres;
session.iv = Nonce::default();
```

---

## Example: Remote Encrypted Command Flow

### Step 1: Remote User Encrypts L3 Command

```rust
// Build plaintext L3 packet
let cmd_id = 0x10;  // PING
let data = b"Hello TROPIC";
let plaintext = [&[cmd_id], data].concat();

// Encrypt with AES-256-GCM
let mut ciphertext = plaintext.clone();
let tag = aesgcm_encrypt(
    &session.encrypt,  // KCMD
    &session.iv,
    b"",
    &mut ciphertext
)?;

// Build encrypted L3 packet
let cmd_size = plaintext.len() as u16;
let l3_packet = [
    &cmd_size.to_be_bytes(),
    &ciphertext,
    &tag
].concat();

// Frame into L2 chunks (if > 252 bytes, split into multiple)
let chunks = chunk_data(&l3_packet, 252);
```

### Step 2: Send Chunks to MCU

For each chunk:
```rust
let l2_frame = build_l2_frame(
    req_id: 0x04,  // ENCRYPTED_CMD_REQ
    data: &chunk
);

send_to_mcu(L2_WRITE_REQ, &l2_frame)?;
```

**MCU blindly forwards** each chunk via SPI.

### Step 3: Read Encrypted Response

```rust
let l3_response = Vec::new();
loop {
    let l2_resp = request_from_mcu(L2_READ_REQ)?;
    
    l3_response.extend_from_slice(l2_resp.data);
    
    if l2_resp.status == RES_OK {
        break;  // Final chunk
    }
    // Continue reading if RES_CONT
}
```

### Step 4: Remote User Decrypts Result

```rust
// Parse encrypted L3 result
let res_size = u16::from_be_bytes(&l3_response[0..2]);
let ciphertext = &l3_response[2..2+res_size];
let tag = &l3_response[2+res_size..2+res_size+16];

// Decrypt with AES-256-GCM
let mut plaintext = ciphertext.to_vec();
aesgcm_decrypt(
    &session.decrypt,  // KRES
    &session.iv,
    b"",
    tag,
    &mut plaintext
)?;

// Increment IV for next command
session.iv.wrapping_inc();

// Parse L3 result
let result_status = plaintext[0];
let result_data = &plaintext[1..];

// Process result (MCU never saw this!)
```

---

## MCU Relay Implementation (Minimal)

### Rust (embedded-hal)

```rust
use embedded_hal::spi::SpiDevice;
use embedded_hal::digital::OutputPin;

const L2_MAX_FRAME_SIZE: usize = 256;
const L2_CMD_ID_GET_RESPONSE: u8 = 0xaa;
const L1_READ_MAX_TRIES: usize = 50;

pub struct SpiRelay<SPI, CS> {
    spi: SPI,
    cs: Option<CS>,
    l2_buf: [u8; L2_MAX_FRAME_SIZE + 1],
}

impl<SPI: SpiDevice, CS: OutputPin> SpiRelay<SPI, CS> {
    pub fn new(spi: SPI, cs: Option<CS>) -> Self {
        Self {
            spi,
            cs,
            l2_buf: [0u8; L2_MAX_FRAME_SIZE + 1],
        }
    }
    
    fn l1_transfer(&mut self) -> Result<u8, SpiError> {
        if let Some(cs) = &mut self.cs {
            cs.set_low()?;
        }
        
        self.spi.transfer_in_place(&mut self.l2_buf)?;
        
        if let Some(cs) = &mut self.cs {
            cs.set_high()?;
        }
        
        Ok(self.l2_buf[0])  // Return chip status
    }
    
    pub fn l2_write(&mut self, frame: &[u8]) -> Result<(), RelayError> {
        // Copy frame to buffer (offset 1, status at 0)
        self.l2_buf[1..1+frame.len()].copy_from_slice(frame);
        
        for _ in 0..L1_READ_MAX_TRIES {
            let status = self.l1_transfer()?;
            
            if status & 0x02 != 0 {  // Alarm bit
                return Err(RelayError::AlarmMode);
            }
            
            if status & 0x01 != 0 {  // Ready bit
                return Ok(());
            }
            
            delay_ms(25);
        }
        
        Err(RelayError::ChipBusy)
    }
    
    pub fn l2_read(&mut self) -> Result<&[u8], RelayError> {
        for _ in 0..L1_READ_MAX_TRIES {
            self.l2_buf.fill(0);
            self.l2_buf[0] = L2_CMD_ID_GET_RESPONSE;
            self.l2_buf[1] = 128;
            
            let status = self.l1_transfer()?;
            
            if status & 0x02 != 0 {
                return Err(RelayError::AlarmMode);
            }
            
            if (status & 0x01 != 0) && (self.l2_buf[1] != 0xff) {
                // Valid response available
                let resp_len = self.l2_buf[2] as usize;
                let frame_len = 1 + 1 + resp_len + 2;
                return Ok(&self.l2_buf[1..1+frame_len]);
            }
            
            delay_ms(25);
        }
        
        Err(RelayError::ChipBusy)
    }
}
```

### Communication Handler (UART/USB/TCP)

```rust
pub fn handle_relay_protocol<COMM: Read + Write>(
    comm: &mut COMM,
    relay: &mut SpiRelay<impl SpiDevice, impl OutputPin>
) -> Result<(), ProtocolError> {
    loop {
        let msg_type = read_u8(comm)?;
        
        match msg_type {
            0x01 => {  // L2_WRITE_REQ
                let len = read_u16_be(comm)?;
                let mut frame = vec![0u8; len as usize];
                comm.read_exact(&mut frame)?;
                
                match relay.l2_write(&frame) {
                    Ok(()) => {
                        send_response(comm, 0x02, &[0x00])?;  // Success
                    },
                    Err(e) => {
                        let code = error_to_code(e);
                        send_response(comm, 0x02, &[code])?;
                    }
                }
            },
            
            0x03 => {  // L2_READ_REQ
                match relay.l2_read() {
                    Ok(frame) => {
                        send_response(comm, 0x04, frame)?;
                    },
                    Err(e) => {
                        let code = error_to_code(e);
                        send_response(comm, 0xFF, &[code])?;
                    }
                }
            },
            
            _ => return Err(ProtocolError::UnknownMessageType),
        }
    }
}
```

---

## Performance Considerations

### Latency Budget

**Single L3 Command** (Ping example):

```
Operation                      Time
────────────────────────────────────────
1. Remote encrypt              ~1 ms
2. Network: Remote → MCU       ~10-100 ms (LAN) / ~50-500 ms (Internet)
3. MCU L2 frame write          ~1 ms
4. L1 SPI transfer             ~0.5 ms (5 MHz, 257 bytes)
5. TROPIC processes            ~5-50 ms (depends on command)
6. MCU L2 frame read           ~1 ms
7. L1 SPI transfer             ~0.5 ms
8. Network: MCU → Remote       ~10-100 ms (LAN)
9. Remote decrypt              ~1 ms
────────────────────────────────────────
Total (LAN):                   ~30-160 ms
Total (Internet):              ~70-660 ms
```

**Multi-Chunk L3 Command** (e.g., 1 KB signature):

Each chunk adds:
- 2x network round-trips (~20-200 ms)
- 2x SPI transfers (~1 ms)

For 4 chunks: +80-800 ms additional

### Bandwidth Requirements

**L2 Frame Overhead**:
- Frame header: 2 bytes (REQ_ID + LEN)
- Frame footer: 2 bytes (CRC-16)
- Total overhead: 4 bytes per chunk

**Relay Protocol Overhead** (Option A):
- Message header: 3 bytes (TYPE + LENGTH)
- Total: 7 bytes per L2 frame

**Example**: 1 KB L3 command
- Encrypted: 1024 + 2 (size) + 16 (tag) = 1042 bytes
- L2 chunks: ceil(1042/252) = 5 chunks
- L2 overhead: 5 × 4 = 20 bytes
- Relay overhead: 5 × 3 = 15 bytes
- **Total transmitted**: 1042 + 20 + 15 = 1077 bytes (~3.3% overhead)

**Sustained Rate** (assuming 100 ms latency):
- 10 commands/second × 1 KB = ~10 KB/s
- Well within typical network capacity

---

## Security Considerations

### What MCU Cannot Do

✅ **MCU cannot**:
- Decrypt L3 commands (no KRES)
- Forge L3 commands (no KCMD)
- Read plaintext data
- Derive session keys (no shipriv or ehpriv)
- Replay old sessions (IV desync detected by remote)

### What MCU CAN Do (Attacks)

⚠️ **Metadata leakage**:
- Command/response sizes (reveals operation type)
- Timing (how long TROPIC processes command)
- Frequency (how often commands issued)

⚠️ **Denial of Service**:
- Drop packets (connection failure)
- Delay packets (latency attack)
- Refuse to forward (censorship)

⚠️ **Replay attacks** (limited):
- Replay old encrypted L3 packets
- Detected by: IV mismatch → AES-GCM tag failure
- But: MCU can force session reset and replay from start

⚠️ **Chip reset attack**:
- MCU could power-cycle TROPIC01
- Forces session re-establishment
- Remote detects via unexpected `NoSession` error

### Mitigation Strategies

1. **TLS between Remote and MCU**:
   - Encrypt relay protocol
   - Prevents network observer from seeing encrypted L3 data
   - MCU still sees plaintext relay messages

2. **Challenge-Response on Reconnect**:
   - Remote detects unexpected session loss
   - Requires MCU to prove continuity (e.g., sign with TEE key)

3. **Audit Logging**:
   - MCU logs all transactions with timestamps
   - Remote can request audit log to detect tampering

4. **Hardware Watchdog**:
   - Detect if MCU reboots unexpectedly
   - Flag potential chip reset attacks

---

## Comparison to Other Architectures

| Feature | MCU Relay | TEE-Based | zkVM Proof |
|---------|-----------|-----------|------------|
| Remote crypto control | ✅ Full | ⚠️ Shared | ✅ Full |
| MCU sees plaintext | ❌ No | ✅ Yes | ✅ Yes (local) |
| Latency | ⚠️ High (network) | ✅ Low (local) | ✅ Low (local) |
| Bandwidth | ⚠️ Moderate | ✅ Minimal | ⚠️ High (proof) |
| MCU trust required | ⚠️ Partial (DoS) | ✅ Yes (attestation) | ⚠️ Partial |
| Remote verification | ❌ No | ✅ Yes (TEE attest) | ✅ Yes (zkVM proof) |
| Network requirement | ❌ Always | ✅ Optional | ✅ Optional |
| Hardware requirement | ✅ Any MCU | ⚠️ TEE support | ✅ Any MCU |

---

## Use Cases

### ✅ Best Fit

1. **Remote HSM** (Hardware Security Module):
   - Cloud service controls TROPIC01 in remote datacenter
   - MCU in datacenter just bridges SPI to network
   - Acceptable latency for key operations

2. **Air-Gapped Development**:
   - Dev machine controls TROPIC01 via isolated test MCU
   - MCU provides physical isolation
   - Network = USB/UART (low latency)

3. **Multi-Tenant Device**:
   - Multiple remote users share one TROPIC01
   - MCU relay multiplexes access
   - Each user has own pairing key (slot 0, 1, 2...)

### ⚠️ Marginal Fit

1. **IoT Device** (edge deployment):
   - Too much network latency for real-time operations
   - TEE-based or local crypto preferred
   - But: Could work for infrequent operations (daily attestation)

2. **Mobile App Control**:
   - User's phone controls TROPIC01 in device via BLE/WiFi
   - Latency acceptable for user-initiated operations
   - Battery drain from crypto on phone

### ❌ Poor Fit

1. **Real-Time Signing** (< 10ms latency required):
   - Network round-trip too slow
   - Use local MCU with TEE instead

2. **Offline Operation Required**:
   - No network = no remote crypto
   - Must use local keys or zkVM proof post-facto

---

## Implementation Roadmap

### Phase 1: Minimal Relay (1-2 days)

- [ ] MCU firmware with SPI relay (L1 layer only)
- [ ] Simple binary protocol (Option A)
- [ ] UART/USB communication
- [ ] Test with manual L2 frame crafting

### Phase 2: Remote Library (3-5 days)

- [ ] Rust library for remote user
- [ ] L2 frame construction/parsing
- [ ] Noise handshake implementation
- [ ] L3 encryption/decryption
- [ ] Session management

### Phase 3: Example Application (2-3 days)

- [ ] CLI tool: remote TROPIC01 control
- [ ] Commands: handshake, ping, sign, get_random
- [ ] Error handling and retry logic
- [ ] Performance benchmarks

### Phase 4: Production Hardening (1-2 weeks)

- [ ] TLS between remote and MCU
- [ ] Challenge-response authentication
- [ ] Audit logging
- [ ] Multi-chunk optimization
- [ ] Connection pooling

---

## Conclusion

**MCU as SPI Relay is feasible** and provides strong security:

✅ **Pros**:
- Remote user has full cryptographic control
- MCU never sees session keys or plaintext
- Works with any MCU (no TEE required)
- Simple, auditable design

⚠️ **Cons**:
- High latency (network round-trips)
- Moderate bandwidth usage
- Requires persistent network connection
- Metadata leakage (sizes, timing)

**Best for**: Remote HSM, development tools, air-gapped systems, multi-tenant devices

**Not ideal for**: Real-time operations, offline use, latency-sensitive applications

**Next Steps**: Choose between:
1. **Build MCU relay** for immediate remote control
2. **Design signature-based proof** for simpler attestation (no zkVM complexity)
3. **Continue zkVM work** for complete offline attestation

Which path interests you most?
