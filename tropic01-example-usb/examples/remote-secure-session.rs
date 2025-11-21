/// Example to start a remote secure session, with an untrusted host.
///
/// Proof-of-concept:
///
/// Alice and Bob are both equipped with a secure element (tropic01) which
/// can be used to securely:
///
/// 1. generate random values
/// 2. maintain a monotonic counter
/// 3. perform ECC operations such as ecdsa & eddsa signing
///
///
/// Communication with the secure element is done via a host MCU, which is under
/// the control of the operator, meaning that Alice and Bob each control their own
/// MCU. The host MCU and secure element can establish a secure session which protects
/// the communication against tampering. Hence, The operator can be certain that the inputs
/// it sends to the secure element will not be modified, and the other way around, it can
/// be certain that the outputs it receives are originating from the secure element.
///
/// However, the outputs of the secure element are not signed, and it is therefore not
/// possible, for the operator (e.g. Bob) to prove to a remote party (e.g. Alice) that
/// some output is from the expected secure element in response to some expected input.
///
/// This little proof-of-concept proposes to mitigate this issue by allowing the remote
/// party, Alice, to generate the secret values necessary to establish the secure channel
/// between Bob's MCU and Bob's secure element. Alice sends over the public values to Bob,
/// which can then be used to establish the secure channel. Hereafter, Alice can then
/// send encrypted commands, which Bob simply passes to the secure element through the
/// established secure session. Bob cannot decrypted the commands sent by Alice, only the
/// secure element can, and vice-versa, Bob cannot decrypt the oututs from the secure
/// element, only Alice can. From Bob's perspective, he's engaged in what could be called
/// a "blind secure session" with its own secure element, meanwhile Alice is engaged in a
/// remote secure session with Bob's secure element.
///
/// The protocol steps are as follows:
///
/// 1. Bob sends the certificate chain of its secure element to Alice
/// 2. Alice verifies the certificate chain and extracts the device public key (stpub),
///    for which Bob's secure element has a corresonding private key (stpriv), which Bob
///    himself cannot extract out (the key is provisioned at fab time by TropicSquare)
/// 3. Alice generates the following keys, used to establish a secure channel between
///    Bob's MCU and tropic01
///
///    * pairing key pair: (sh0pub, sh0priv)
///    * ephemeral key pair: (ehpub, ehpriv)
///
/// 4. Alice sends sh0pub and ehpub to Bob
/// 5. Bob provisions the secure element with the pairing public key sh0pub, in slot 0
/// 6. Bob passes (ehpub, pairing_key_index) to the MCU which sends a handshake request to
///    the secure element: handshake_req(ehpub, pairing_key_index)
/// 7. Bob sends the handshake response from the secure element to Alice --
///    the handshake response contains the exchange public key (etpub) and authentication tag
///    (ttauth) from the secure element
/// 8. Alice uses the secure element's public values (`etpub`, `ttauth`), her secret values
///    (`ehpriv`, `sh0priv`) and the secure element's public key (`stpub`), where:
///
///    * `etpub` is the secure element's ephemeral exchange public key X25519
///    * `ttauth` is the secure element's authentication tag
///    * `ehpriv` is Alice's ephemeral exchange private key X25519
///    * `sh0priv` is Alice's pairing private key, for the secure element's pairing publi key slot 0
///    * `stpub` is Bob's secure element public key, extracted out of the certificate chain, signed
///
///    Using these values Alice derives the diffie-hellman (ECDH) shared secret for `ehpriv` and
///    `etpub`, to which she applies an HMAC Key Derivation Function (HKDF), along with the
///    protocol name: ck = HKDF(Noise_KK1_25519_AESGCM_SHA256, ECDH(ehpriv, etpub)). A second
///    shared secret is computed for `sh0priv` and `etpub`, and pass to HKDF with ck:
///    ck = HKDF(ck, ECDH(sh0priv, etpub)). A third shared secret is computed for `ehprv` and
///    `stpub`, and passed along to HKDF, with the new ck, kauth: HKDF(ck, ECDH(ehpriv, stpub)).
///    The last computed ck value is used to derive the encryption and decryption keys, which Alice
///    can use to encrypt commands to the remote secure element, and decrypt responses from the
///    remote secure element: (kcmd, kres) = HKDF(ck, empty_string). But before using these keys,
///    Alice must verify the ciphertext `kauth` against the tag `ttauth` and the hash,
///    HASH_256(ROTOCOL_NAME, sh0pub, stpub, ehpub, pkey_index, etpub). Note that the hash contains
///    `stpub` which is tied to the secure element's certificate, and `sh0pub` which is expected to
///    be stored in the secure element's pairing key slot 0. Loosely speaking if the verification
///    is succcesful, Alice can trust that the encryption and decryption keys are tied to a secure
///    session with the secure element uniquely identified by stpub, for her corresponding secret
///    values (ehpriv, sh0priv). This loosely mean that the secure element is authentic, is
///    provisioned with Alice's public key sh0pub, and that communications between Alice and Bob's
///    secure element cannot be decrypted other than by Alice and the secure element itself. Hence,
///    Alice's commmands sent to the secure element are expected to be delivered with integrity and
///    confidentiality (?), and responses from the secure element sent to Alice are also expected
///    preserve integrity and confidentiality.
///
///
/// IMPORTANT Limitations:
///
/// 1. Tropic01 only has 4 pairing key slots, which means that this protocol would only allow
///    Bob to communicate with 4 users! :(
/// 2. The secure element firmware version (e.g. git commit hash) cannot be remotely verified,
///    which means that Alice cannot know which firmware version is running except that the
///    firmware is signed by TropicSquare, since an authentic secure element will only boot
///    firmware signed by TropicSquare or an established vendor.
///
/// IMPORTANT Notes:
///
/// 1. Verifying the certificate chain contributes to binding the stpub key to the chip serial
///    number (S/N), as both are included in the certificate. However only stpub is involved in
///    the handshake protocol.
/// 2. Perhaps an L3 command (encrypted) to retrieve the chip serial number could be added in the
///    application (RISC-V) firmwware.
///    not involved in the handshake.
///
use std::env;

use rand_core::OsRng;
use tropic01::RemoteTropic01;
use tropic01::Tropic01;
use tropic01::X25519Dalek;
use tropic01::keys::SH0PRIV_PROD;
use tropic01::keys::SH0PUB_PROD;
use tropic01_example_usb::port::UsbDevice;
use x25519_dalek::PublicKey;
use x25519_dalek::StaticSecret;

#[tokio::main]
async fn main() -> Result<(), anyhow::Error> {
    env_logger::init();

    let args: Vec<String> = env::args().collect();
    let port_name = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| "/dev/ttyACM0".to_string());

    let baud_rate = args
        .get(2)
        .and_then(|s| s.parse().ok())
        .filter(|&r| [4800, 9600, 19200, 38400, 115200].contains(&r))
        .unwrap_or(115200);

    println!(
        "[Bob] Opening TS1302 dongle on {} @ {} baud",
        port_name, baud_rate
    );

    let usb_device = UsbDevice::new(&port_name, baud_rate)?;
    let mut bob_mcu = Tropic01::new(usb_device);

    println!("[Bob] retrieves the certificate chain and sends it to Alice");
    let cert_chain = bob_mcu.get_info_cert_store()?;

    // Bob send(cert_chain) --> Alice
    println!("[Bob] sends the certificate chain of its secure element to Alice");

    println!("[Alice] verifies the certificate chain and extracts the device public key (stpub),");
    println!("        for which Bob's secure element has a corresonding private key (stpriv),");
    println!("        which Bob himself cannot extract out (the key is provisioned at fab time by");
    println!("        TropicSquare");

    // Alice verifies the certificate chain
    // TODO verify cert chain
    // if valid, extracts the device public key (stpub)
    let stpub_bytes = cert_chain.stpub()?;
    let stpub = x25519_dalek::PublicKey::from(stpub_bytes);

    println!("[Alice] generates the following keys, used to establish a secure channel between");
    println!("        Bob's MCU and tropic01");
    println!("");
    println!("        * pairing key pair: (sh0pub, sh0priv)");
    println!("        * ephemeral key pair: (ehpub, ehpriv)");
    println!("");
    println!("[Alice] sends sh0pub and ehpub to Bob");
    let csprng = OsRng;
    let ehpriv = StaticSecret::random_from_rng(csprng);
    let ehpub = PublicKey::from(&ehpriv);

    // Alice sends over only the public values to Bob, who will initiate a handshake
    // with tropic01
    //
    // Alice send(ehpub, pairing_key_index) --> Bob
    let pairing_key_index = 0;

    // Bob initiates handshake and sends the response to Alice
    println!("[Bob] provisions the secure element with the pairing public key sh0pub, in slot 0");
    println!("[Bob] passes (ehpub, pairing_key_index) to the MCU which sends a handshake request to");
    println!("      the secure element: handshake_req(ehpub, pairing_key_index)");
    println!("[Bob] sends the handshake response from the secure element to Alice --");
    println!("      the handshake response contains the exchange public key (etpub) and");
    println!("      authentication tag (ttauth) from the secure element");
    let handshake_response = bob_mcu.handshake_req::<X25519Dalek>(ehpub, pairing_key_index)?;

    // Alice now handles the handshake response
    let mut alice = RemoteTropic01::new();
    let sh0pub: PublicKey = SH0PUB_PROD.into();
    let sh0priv: StaticSecret = SH0PRIV_PROD.into();
    let _ = alice.remote_session_start(
        &X25519Dalek,
        sh0pub,
        sh0priv,
        ehpub,
        ehpriv,
        stpub,
        pairing_key_index,
        handshake_response,
    );

    let encrypted_cmd = alice.get_random_value_cmd(7)?;
    println!(
        "[Alice] encrypted command packets can be sent to Bob: {:?}",
        encrypted_cmd
    );

    // TODO:
    //
    // 1. Alice sends encrypted command to Bob
    // 2. Bob's MCU sends encrypted command packets to tropic01 via an L2 request

    //l2_send_encrypted_cmd(encrypted_cmd, &mut bob_mcu.l2_buf, &mut bob_mcu.spi,
    // &mut bob_mcu.cs)?; let l3_response_packets =
    // bob_mcu.send_encrypted_cmd(encrypted_cmd)?; let (ciphertext, tag,
    // l3_result_packets) = bob_mcu.send_encrypted_cmd(encrypted_cmd)?;
    let (ciphertext, tag) = bob_mcu.send_encrypted_cmd(encrypted_cmd)?;
    //let l3_result_packets = bob_mcu.send_encrypted_cmd(encrypted_cmd)?;
    //println!("l3 result packets: {:?}", l3_result_packets);
    println!("[Bob] ciphertext: {:?}", ciphertext);
    println!("[Bob] tag: {:?}", tag);
    //println!("l3_result_packets ciphertext: {:?}",
    // l3_result_packets._ciphertext); println!("l3_result_packets tag: {:?}",
    // l3_result_packets._tag);

    // 3. Bob receives tropic01's encrypted response and sends it to Alice
    // 4. Alice decrypts the response
    let decrypted_response = alice.decrypt_l3_response(ciphertext, tag);
    println!("[Alice] decrypted response: {:?}", decrypted_response);

    Ok(())
}
