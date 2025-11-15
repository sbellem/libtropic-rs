/// Example to start a remote secure session
/// 
/// Proof-of-concept: Alice, a remote user, sends a request to Bob, for
/// random value, from his tropic01 secure element. Alice does not trust
/// Bob to pass her request with integrity, and hence wants to send the
/// command to the remote secure element herself.
use std::env;

use rand_core::OsRng;
use tropic01::Tropic01;
use tropic01::Error;
use tropic01::X25519Dalek;
use tropic01::process_handshake;
use tropic01::RemoteSession;
use tropic01::L3CmdId;
use tropic01::DecryptedL3CommandPacket;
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
        "Opening TS1302 dongle on {} @ {} baud",
        port_name, baud_rate
    );

    let usb_device = UsbDevice::new(&port_name, baud_rate)?;
    let mut tropic = Tropic01::new(usb_device);

    // Alice generates the secrets and their public values
    let csprng = OsRng;
    let ehpriv = StaticSecret::random_from_rng(csprng);
    let ehpub = PublicKey::from(&ehpriv);
    let sh0pub = SH0PUB_PROD.into();
    let sh0priv = SH0PRIV_PROD.into();

    // Alice sends over only the public values to Bob, who will initiate a handshake
    // with tropic01
    //
    // Alice send(ehpub, pairing_key_index) --> Bob
    let pairing_key_index = 0;

    // Bob initiates handshake and sends the response to Alice
    // Bob also retrieves the certificate chain and sends it to Alice
    let handshake_response = tropic.handshake_req::<X25519Dalek>(ehpub, pairing_key_index)?;
    
    // Bob send(etpub, ttauth) --> Alice
    let etpub: [u8; 32] = handshake_response
        .etpub
        .try_into()
        .expect("response to contain public key (32 bytes)");
    let ttauth: [u8; 16] = handshake_response
        .ttauth
        .try_into()
        .expect("response to contain authentication tag (16 bytes)");
    
    let cert_chain = tropic.get_info_cert_store()?;
    
    // Bob send(cert_chain) --> Alice

    // Alice verifies the certificate chain 
    // TODO verify cert chain
    // if valid, extracts the device public key (stpub)
    let stpub_bytes = cert_chain.stpub()?;
    let stpub = x25519_dalek::PublicKey::from(stpub_bytes);

    // Alice now handles the handshake response
    let (kcmd, kres) = process_handshake(
        &X25519Dalek,
        etpub.into(),
        ehpub,
        ehpriv,
        sh0pub,
        sh0priv,
        stpub.into(),
        ttauth,
        pairing_key_index,
    ).unwrap();
    //.map_err(|_| Error::HandshakeFailed)?;

    let remote_session = RemoteSession::new(kcmd, kres);
    println!("remote session nonce: {:?}", remote_session.nonce());

    // Alice now has a remote session object with which she can encrypt and
    // decrypt L3 commands
    //
    // Alice will now encrypt an L3 command to get a random value
    let n = 7;
    let data = [&[n][..]];
    let cmd_raw = DecryptedL3CommandPacket::new(L3CmdId::RandomValueGet as u8, &data[..]);

    //let res = tropic.get_random_value(6)?;
    //println!("random value get: {res:x?}");

    Ok(())
}
