/// Example to start a remote secure session
/// 
/// Proof-of-concept: Alice, a remote user, sends a request to Bob, for a
/// random value, from his tropic01 secure element. Alice does not trust
/// Bob to pass her request with integrity, and hence wants to send the
/// command to the remote secure element herself.
///
/// In order to achieve this, Alice generates herself the following keys, used
/// to establish a secure channel between Bob's MCU and tropic01.
///
/// 1. Pairing key pair: (sh0pub, sh0priv)
/// 2. ephemeral key pair: (ehpub, ehpriv)
///
/// IMPORTANT Limitation: tropic01 only has 4 pairing key slots, which means, that this
/// protocol would only allow Bob to communicate with 4 users! :(
///
use std::env;

use rand_core::OsRng;
use tropic01::Tropic01;
use tropic01::RemoteTropic01;
use tropic01::Error;
use tropic01::X25519Dalek;
use tropic01::process_handshake;
use tropic01::RemoteSession;
use tropic01::L3CmdId;
use tropic01::DecryptedL3CommandPacket;
use tropic01::l2_send_encrypted_cmd;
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
        "[bob] Opening TS1302 dongle on {} @ {} baud",
        port_name, baud_rate
    );

    let usb_device = UsbDevice::new(&port_name, baud_rate)?;
    let mut bob_mcu = Tropic01::new(usb_device);

    // Alice generates the secrets and their public values
    let csprng = OsRng;
    let ehpriv = StaticSecret::random_from_rng(csprng);
    let ehpub = PublicKey::from(&ehpriv);

    // Bob retrieves the certificate chain and sends it to Alice
    let cert_chain = bob_mcu.get_info_cert_store()?;
    
    // Bob send(cert_chain) --> Alice

    // Alice verifies the certificate chain 
    // TODO verify cert chain
    // if valid, extracts the device public key (stpub)
    let stpub_bytes = cert_chain.stpub()?;
    let stpub = x25519_dalek::PublicKey::from(stpub_bytes);

    // Alice sends over only the public values to Bob, who will initiate a handshake
    // with tropic01
    //
    // Alice send(ehpub, pairing_key_index) --> Bob
    let pairing_key_index = 0;

    // Bob initiates handshake and sends the response to Alice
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
    println!("[alice] encrypted command packets can be sent to Bob: {:?}", encrypted_cmd);

    // TODO:
    //
    // 1. Alice sends encrypted command to Bob
    // 2. Bob's MCU sends encrypted command packets to tropic01 via an L2 request
    
    //l2_send_encrypted_cmd(encrypted_cmd, &mut bob_mcu.l2_buf, &mut bob_mcu.spi, &mut bob_mcu.cs)?;
    //let l3_response_packets = bob_mcu.send_encrypted_cmd(encrypted_cmd)?;
    //let (ciphertext, tag, l3_result_packets) = bob_mcu.send_encrypted_cmd(encrypted_cmd)?;
    let (ciphertext, tag) = bob_mcu.send_encrypted_cmd(encrypted_cmd)?;
    //let l3_result_packets = bob_mcu.send_encrypted_cmd(encrypted_cmd)?;
    //println!("l3 result packets: {:?}", l3_result_packets);
    println!("[bob] ciphertext: {:?}", ciphertext);
    println!("[bob] tag: {:?}", tag);
    //println!("l3_result_packets ciphertext: {:?}", l3_result_packets._ciphertext);
    //println!("l3_result_packets tag: {:?}", l3_result_packets._tag);

    // 3. Bob receives tropic01's encrypted response and sends it to Alice
    // 4. Alice decrypts the response
    let decrypted_response = alice.decrypt_l3_response(ciphertext, tag);
    println!("[alice] decrypted response: {:?}", decrypted_response);

    Ok(())
}
