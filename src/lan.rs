//! Legacy local miIO for Mi Air Purifier 2 only. No cloud account, broadcast,
//! discovery, Python, or arbitrary method forwarding. Reference: python-miio
//! miio/{miioprotocol,protocol,integrations/zhimi/airpurifier/airpurifier}.py.
//! MD5 and CBC are required by these old devices, not a recommended protocol
//! for new products. Use on a trusted LAN only.

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use aes::Aes128;
use md5::{Digest, Md5};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const PORT: u16 = 54321;
const LIMIT: usize = 4096;
const TIMEOUT: Duration = Duration::from_millis(2500);
const M1: &str = "zhimi.airpurifier.m1";
const M2: &str = "zhimi.airpurifier.m2";
const BAD_PACKET: &str = "miIO 回复格式无效，未确认操作";
const NET_ERROR: &str = "无法与净化器通信，请检查同一局域网、IP 和 UDP 54321";
const HELLO_TIMEOUT: &str = "净化器握手超时，请检查设备 IP 和局域网隔离";
const RPC_TIMEOUT: &str = "miIO 请求超时，操作未确认，请检查网络和设备 Token";
const BUDGET_END: &str = "shutdown deadline reached";
const OFF: &str = "净化器已关闭，已跳过调速";

pub struct Lan {
    target: SocketAddrV4,
    token: Zeroizing<[u8; 16]>,
    cancelled: Option<Arc<AtomicBool>>,
    send_gate: Option<Arc<Mutex<()>>>,
}

impl Lan {
    pub(crate) fn cancel_on(&mut self, flag: Arc<AtomicBool>, gate: Arc<Mutex<()>>) {
        self.cancelled = Some(flag);
        self.send_gate = Some(gate);
    }
    /// Validate configuration locally; this constructor does not use the network.
    pub fn new(ip: &str, token: &str) -> Result<Self, String> {
        let ip = ip
            .trim()
            .parse::<Ipv4Addr>()
            .map_err(|_| "请填写局域网 IPv4 地址")?;
        if !ip.is_private() || matches!(ip.octets()[3], 0 | 255) {
            return Err("仅允许单台设备的私有 IPv4 地址，末段不能是 0 或 255".into());
        }
        let s = token.trim();
        if s.len() != 32 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("设备 Token 应为 32 位十六进制字符".into());
        }
        let mut key = Zeroizing::new([0u8; 16]);
        for (i, byte) in key.iter_mut().enumerate() {
            *byte =
                u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| "设备 Token 格式错误")?;
        }
        if *key == [0; 16] || *key == [255; 16] {
            return Err("请填写有效设备 Token，不能使用全零或全 F 占位值".into());
        }
        Ok(Self {
            target: SocketAddrV4::new(ip, PORT),
            token: key,
            cancelled: None,
            send_gate: None,
        })
    }

    /// The handshake alone is NOT proof of identity. Every new connection,
    /// including every write path, requires a verified miIO.info response.
    fn session(&self) -> Result<(Session<'_>, &'static str), String> {
        self.session_options(TIMEOUT, None, &mut |_| {})
    }

    fn session_options(
        &self,
        timeout: Duration,
        deadline: Option<Instant>,
        stage: &mut impl FnMut(&'static str),
    ) -> Result<(Session<'_>, &'static str), String> {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|f| f.load(Ordering::Acquire))
        {
            return Err("monitor cancelled".into());
        }
        stage("handshake");
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|_| NET_ERROR)?;
        socket
            .set_read_timeout(Some(timeout))
            .map_err(|_| NET_ERROR)?;
        socket
            .set_write_timeout(Some(timeout))
            .map_err(|_| NET_ERROR)?;
        // A connected UDP socket filters incoming datagrams to this peer only.
        socket.connect(self.target).map_err(|_| NET_ERROR)?;
        let mut hello = [0xff; 32];
        hello[..4].copy_from_slice(&[0x21, 0x31, 0, 32]);
        let io = IoGuard {
            deadline,
            timeout,
            cancelled: self.cancelled.as_deref(),
            gate: self.send_gate.as_deref(),
        };
        let reply = exchange(&socket, &hello, &io)?;
        if reply.len() != 32 || reply[..4] != hello[..4] {
            return Err("miIO 握手无效，请核对设备 IP".into());
        }
        let did = word(&reply[8..12]);
        if did == 0 || did == u32::MAX {
            return Err("无法确认 miIO 设备编号".into());
        }
        let mut seed = [0u8; 2];
        getrandom::getrandom(&mut seed).map_err(|_| "生成请求编号失败")?;
        let mut session = Session {
            socket,
            token: &self.token,
            io,
            did,
            stamp: word(&reply[12..16]),
            id: u16::from_be_bytes(seed) % 9998,
        };
        // Never read, return or print any token from a handshake/miIO.info.
        stage("authenticate-model");
        let info = session.call("miIO.info", json!([]))?;
        let model = match info.get("model").and_then(Value::as_str) {
            Some(M1) => M1,
            Some(M2) => M2,
            _ => return Err("未确认是米家空气净化器 2（m1/m2），拒绝控制".into()),
        };
        Ok((session, model))
    }

    pub fn probe(&self) -> Result<String, String> {
        self.session().map(|(_, model)| model.to_owned())
    }

    pub fn snapshot(&self) -> Result<(bool, &'static str, Option<u8>), String> {
        let state = self.session()?.0.state()?;
        let mode = match state.mode.as_str() {
            "auto" => "auto",
            "favorite" => "favorite",
            "silent" => "silent",
            "idle" => "idle",
            _ => "other",
        };
        Ok((state.on, mode, state.level))
    }

    pub fn is_on(&self) -> Result<bool, String> {
        Ok(self.session()?.0.state()?.on)
    }

    #[cfg(test)]
    pub fn power_on(&self) -> Result<(), String> {
        self.power_on_when(|| true)
    }

    /// Callers must explicitly schedule startup or recover a verified fault.
    pub fn power_on_when(&self, may_write: impl Fn() -> bool) -> Result<(), String> {
        let (mut session, _) = self.session()?;
        if !session.state()?.on {
            check_writes(&may_write)?;
            session.set("set_power", json!(["on"]))?;
            if !session.state()?.on {
                return Err("开机请求已接收，但设备仍报告关机".into());
            }
        }
        Ok(())
    }

    /// Retry through fresh authenticated sessions. Always read state before re-sending explicit OFF.
    #[cfg(test)]
    pub fn power_off_at_shutdown(&self) -> Result<(), String> {
        self.shutdown_until(Instant::now() + Duration::from_secs(4), |_| {})
    }
    #[cfg(any(windows, test))]
    pub(crate) fn shutdown_until(
        &self,
        deadline: Instant,
        mut trace: impl FnMut(&str),
    ) -> Result<(), String> {
        let mut last = String::new();
        for attempt in 1..=4 {
            if Instant::now() >= deadline {
                break;
            }
            let mut stage = "start";
            let mut mark = |s: &'static str| {
                stage = s;
                trace(&format!("attempt={attempt} stage={s}"));
            };
            let result: Result<(), String> = (|| {
                let (mut session, _) =
                    self.session_options(Duration::from_millis(700), Some(deadline), &mut mark)?;
                mark("read-power");
                if !session.state()?.on {
                    return Ok(());
                }
                mark("send-explicit-off");
                session.set("set_power", json!(["off"]))?;
                for ms in [90, 180, 270] {
                    if !wait_until(deadline, Duration::from_millis(ms)) {
                        return Err(BUDGET_END.into());
                    }
                    mark("verify-off");
                    if !session.state()?.on {
                        return Ok(());
                    }
                }
                Err("device still reports on".into())
            })();
            match result {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last = format!("attempt={attempt} stage={stage}: {err}");
                    trace(&last);
                    if !matches!(
                        err.as_str(),
                        NET_ERROR | HELLO_TIMEOUT | RPC_TIMEOUT | "device still reports on"
                    ) {
                        return Err(last);
                    }
                    if attempt < 4 && !wait_until(deadline, Duration::from_millis(80)) {
                        break;
                    }
                }
            }
        }
        Err(format!("retry limit/deadline: {last}"))
    }

    #[cfg(test)]
    pub fn auto(&self) -> Result<(), String> {
        let (mut session, _) = self.session()?;
        let state = session.state()?;
        if !state.on {
            return Err(OFF.into());
        }
        if state.mode != "auto" {
            session.set("set_mode", json!(["auto"]))?;
            let actual = session.state()?;
            if !actual.on || actual.mode != "auto" {
                return Err("未能回读确认自动模式".into());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn favorite(&self, level: u8) -> Result<(), String> {
        self.favorite_when(level, || true)
    }

    pub fn favorite_when(&self, level: u8, may_write: impl Fn() -> bool) -> Result<(), String> {
        if level > 17 {
            return Err("最爱模式档位必须是 0 至 17".into());
        }
        let (mut session, _) = self.session()?;
        let mut state = session.state()?;
        if !state.on {
            return Err(OFF.into());
        }
        // Program the stored speed before switching modes. If the appliance
        // rejects it, do not activate a stale (possibly louder) Favorite speed.
        if state.level != Some(level) {
            check_writes(&may_write)?;
            session.set("set_level_favorite", json!([level]))?;
            state = session.state()?;
            if !state.on {
                return Err(OFF.into());
            }
            if state.level != Some(level) {
                return Err("未能回读确认最爱档位，已跳过模式切换".into());
            }
        }
        if state.mode != "favorite" {
            check_writes(&may_write)?;
            session.set("set_mode", json!(["favorite"]))?;
            let actual = session.state()?;
            if !actual.on || actual.mode != "favorite" || actual.level != Some(level) {
                return Err("未能回读确认最爱模式和档位".into());
            }
        }
        Ok(())
    }
}

fn check_writes(may_write: &impl Fn() -> bool) -> Result<(), String> {
    if may_write() {
        Ok(())
    } else {
        Err("control changed; no further device writes were sent".into())
    }
}

struct State {
    on: bool,
    mode: String,
    level: Option<u8>,
}

struct Session<'a> {
    socket: UdpSocket,
    token: &'a [u8; 16],
    io: IoGuard<'a>,
    did: u32,
    stamp: u32,
    id: u16,
}

impl Session<'_> {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.id = self.id % 9998 + 1;
        let request = json!({"id": self.id, "method": method, "params": params});
        let packet = encode(self.token, self.did, self.stamp.wrapping_add(1), &request)?;
        let raw = exchange(&self.socket, &packet, &self.io)?;
        let (stamp, mut response) = decode(self.token, self.did, &raw)?;
        if response.get("id").and_then(Value::as_u64) != Some(self.id as u64) {
            return Err("miIO 回复编号不匹配，未确认操作".into());
        }
        if response.get("error").is_some() {
            // Do not echo device-supplied text or diagnostics: miIO.info
            // can contain account, network, and credential information.
            return Err(format!("净化器拒绝了 {method} 请求"));
        }
        self.stamp = stamp;
        let result = response.get_mut("result").ok_or(BAD_PACKET)?.take();
        Ok(result)
    }

    fn set(&mut self, method: &str, params: Value) -> Result<(), String> {
        let result = self.call(method, params)?;
        if result == json!(["ok"]) || result == "ok" {
            Ok(())
        } else {
            Err(format!("{method} 没有收到成功确认"))
        }
    }

    fn state(&mut self) -> Result<State, String> {
        let result = self.call("get_prop", json!(["power", "mode", "favorite_level"]))?;
        let values = result
            .as_array()
            .filter(|a| a.len() == 3)
            .ok_or(BAD_PACKET)?;
        let on = match values[0].as_str() {
            Some("on") => true,
            Some("off") => false,
            _ => return Err("无法确认净化器电源状态".into()),
        };
        Ok(State {
            on,
            mode: values[1].as_str().unwrap_or_default().to_owned(),
            level: values[2].as_u64().filter(|v| *v <= 17).map(|v| v as u8),
        })
    }
}

/// Single exchange: no hidden repeated writes on lost acknowledgments. The
/// caller can reconnect and read back the state before retrying.
struct IoGuard<'a> {
    deadline: Option<Instant>,
    timeout: Duration,
    cancelled: Option<&'a AtomicBool>,
    gate: Option<&'a Mutex<()>>,
}
impl IoGuard<'_> {
    fn remaining(&self) -> Result<Duration, String> {
        match self.deadline {
            None => Ok(self.timeout),
            Some(d) => d
                .checked_duration_since(Instant::now())
                .filter(|v| !v.is_zero())
                .map(|v| v.min(self.timeout))
                .ok_or_else(|| BUDGET_END.into()),
        }
    }
    fn send(&self, socket: &UdpSocket, request: &[u8]) -> Result<(), String> {
        // Fence only the send, never hold a lock while waiting for the peer.
        let _lock = self
            .gate
            .map(|g| g.lock().unwrap_or_else(|p| p.into_inner()));
        if self.cancelled.is_some_and(|v| v.load(Ordering::Acquire)) {
            return Err("monitor cancelled".into());
        }
        if self.deadline.is_some() {
            socket
                .set_write_timeout(Some(self.remaining()?))
                .map_err(|_| NET_ERROR)?;
        }
        if socket.send(request).map_err(|_| NET_ERROR)? != request.len() {
            return Err(NET_ERROR.into());
        }
        Ok(())
    }
}
fn wait_until(deadline: Instant, delay: Duration) -> bool {
    let left = deadline.saturating_duration_since(Instant::now());
    std::thread::sleep(delay.min(left));
    Instant::now() < deadline
}
fn exchange(
    socket: &UdpSocket,
    request: &[u8],
    io: &IoGuard<'_>,
) -> Result<Zeroizing<Vec<u8>>, String> {
    io.send(socket, request)?;
    if io.deadline.is_some() {
        socket
            .set_read_timeout(Some(io.remaining()?))
            .map_err(|_| NET_ERROR)?;
    }
    let mut buf = Zeroizing::new(vec![0; LIMIT + 1]);
    let n = socket.recv(&mut buf).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock if request.len() == 32 => {
            HELLO_TIMEOUT
        }
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => RPC_TIMEOUT,
        _ => NET_ERROR,
    })?;
    if n > LIMIT {
        return Err(BAD_PACKET.into());
    }
    buf.truncate(n);
    Ok(buf)
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

type Secret = Zeroizing<[u8; 16]>;

fn keys(token: &[u8; 16]) -> (Secret, Secret) {
    let key: Secret = Zeroizing::new(Md5::digest(token).into());
    let iv = Md5::new()
        .chain_update(&key[..])
        .chain_update(token)
        .finalize();
    (key, Zeroizing::new(iv.into()))
}

fn checksum(header: &[u8], token: &[u8; 16], body: &[u8]) -> [u8; 16] {
    Md5::new()
        .chain_update(header)
        .chain_update(token)
        .chain_update(body)
        .finalize()
        .into()
}

fn encode(token: &[u8; 16], did: u32, stamp: u32, value: &Value) -> Result<Vec<u8>, String> {
    let mut data = serde_json::to_vec(value).map_err(|_| "miIO 请求编码失败")?;
    data.push(0); // The legacy protocol sends NUL-terminated JSON.
    let (key, iv) = keys(token);
    let body = cbc::Encryptor::<Aes128>::new((&*key).into(), (&*iv).into())
        .encrypt_padded_vec_mut::<Pkcs7>(&data);
    let len = u16::try_from(32 + body.len()).map_err(|_| "miIO 请求过长")?;
    let mut packet = Vec::with_capacity(len as usize);
    packet.extend_from_slice(&[0x21, 0x31]);
    packet.extend_from_slice(&len.to_be_bytes());
    packet.extend_from_slice(&[0; 4]);
    packet.extend_from_slice(&did.to_be_bytes());
    packet.extend_from_slice(&stamp.to_be_bytes());
    packet.extend_from_slice(&checksum(&packet, token, &body));
    packet.extend_from_slice(&body);
    Ok(packet)
}

fn decode(token: &[u8; 16], did: u32, packet: &[u8]) -> Result<(u32, Value), String> {
    if !(48..=LIMIT).contains(&packet.len())
        || !packet.len().is_multiple_of(16)
        || packet[..2] != [0x21, 0x31]
        || u16::from_be_bytes([packet[2], packet[3]]) as usize != packet.len()
        || word(&packet[8..12]) != did
    {
        return Err(BAD_PACKET.into());
    }
    let body = &packet[32..];
    let mac = checksum(&packet[..16], token, body);
    if !bool::from(mac[..].ct_eq(&packet[16..32])) {
        return Err("miIO 校验失败，请核对设备 Token".into());
    }
    let (key, iv) = keys(token);
    let mut data = Zeroizing::new(
        cbc::Decryptor::<Aes128>::new((&*key).into(), (&*iv).into())
            .decrypt_padded_vec_mut::<Pkcs7>(body)
            .map_err(|_| BAD_PACKET)?,
    );
    while data.last() == Some(&0) {
        data.pop();
    }
    let value = serde_json::from_slice(&data).map_err(|_| BAD_PACKET)?;
    Ok((word(&packet[12..16]), value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    const TEST_TOKEN: &str = "000102030405060708090a0b0c0d0e0f";
    const DID: u32 = 12345678;
    const STAMP: u32 = 1700000000;

    fn test_lan() -> Lan {
        Lan::new("192.168.88.12", TEST_TOKEN).unwrap()
    }

    #[test]
    fn local_validation_never_issues_a_request() {
        for ip in [
            "8.8.8.8",
            "127.0.0.1",
            "0.0.0.0",
            "192.168.2.255",
            "172.32.0.1",
            "localhost",
            "::1",
            "10.0.0.1:54321",
        ] {
            assert!(Lan::new(ip, TEST_TOKEN).is_err());
        }
        for token in [
            "",
            "假",
            "00000000000000000000000000000000",
            "ffffffffffffffffffffffffffffffff",
            "xx0102030405060708090a0b0c0d0e0f",
        ] {
            assert!(Lan::new("10.0.0.2", token).is_err());
        }
        assert!(Lan::new("172.31.2.1", &TEST_TOKEN.to_uppercase()).is_ok());
        // Invalid level must be rejected even before a handshake.
        assert!(test_lan().favorite(18).unwrap_err().contains("17"));
    }

    fn bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn independent_request_and_reply_vectors() {
        // Generated separately using Python hashlib, cryptography AES-CBC,
        // PKCS7(128), struct.pack(">HHIII") and a synthetic 00..0f token.
        let lan = test_lan();
        let req = json!({"id": 123, "method": "miIO.info", "params": []});
        assert_eq!(
            encode(&lan.token, DID, STAMP, &req).unwrap(),
            bytes(concat!(
                "213100500000000000bc614e6553f100e48bb1ec25c78d19a867ac234f3ffde3",
                "5c1ea83475ceee90624fd7071b29dddd9208fc6f478436beccd27a65df9c58e4",
                "6b4d411f315b830d50da30770577d932"
            ))
        );
        let packet = bytes(concat!(
            "213100600000000000bc614e6553f100f59c5b58ff2bebc744181f76e9b7bedc",
            "28499c859de2e7844d6d236f460fca5fd5c73a5ac5763d61bd6c696ebee263e3",
            "3a6dd55484f3c97d4d2ebb96f8ba84278d5d080d80487a90b01c175c88b7661e"
        ));
        let (stamp, body) = decode(&lan.token, DID, &packet).unwrap();
        assert_eq!(stamp, STAMP);
        assert_eq!(body, json!({"id":123,"result":{"model":M1}}));
        assert!(decode(&lan.token, DID + 1, &packet).is_err());
        assert!(decode(&[0x44; 16], DID, &packet).is_err());
        for len in 0..packet.len() {
            assert!(decode(&lan.token, DID, &packet[..len]).is_err());
        }
        for i in 0..packet.len() {
            let mut corrupt = packet.clone();
            corrupt[i] ^= 1;
            assert!(decode(&lan.token, DID, &corrupt).is_err());
        }
    }

    type Step = (&'static str, Value, Value);

    fn info(model: &str) -> Step {
        (
            "miIO.info",
            json!([]),
            json!({"result":{"model":model, "token":"private"}}),
        )
    }

    fn props(on: &str, mode: &str, level: u8) -> Step {
        (
            "get_prop",
            json!(["power", "mode", "favorite_level"]),
            json!({"result":[on, mode, level]}),
        )
    }

    fn ack(method: &'static str, params: Value) -> Step {
        (method, params, json!({"result":["ok"]}))
    }

    /// The private target override exists only inside this test module.
    /// Every request goes to the ephemeral loopback simulator; no real device.
    fn using_fake<T>(steps: Vec<Step>, action: impl FnOnce(&Lan) -> T) -> T {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut lan = test_lan();
        lan.target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, socket.local_addr().unwrap().port());
        let worker = thread::spawn(move || {
            let key = test_lan().token;
            let mut buf = [0; LIMIT];
            let mut previous = None;
            let mut stamp = STAMP;
            for (method, params, mut reply) in steps {
                if method == "miIO.info" {
                    if reply.get("_lose_first_hello") == Some(&Value::Bool(true)) {
                        let (n, _) = socket.recv_from(&mut buf).unwrap();
                        assert_eq!(n, 32);
                    }
                    let (n, source) = socket.recv_from(&mut buf).unwrap();
                    if let Some(ms) = reply.get("_delay_hello_ms").and_then(Value::as_u64) {
                        thread::sleep(Duration::from_millis(ms));
                    }
                    assert_eq!(n, 32);
                    assert_eq!(buf[..4], [0x21, 0x31, 0, 32]);
                    assert_eq!(buf[4..32], [0xff; 28]);
                    buf[4..8].fill(0);
                    buf[8..12].copy_from_slice(&DID.to_be_bytes());
                    buf[12..16].copy_from_slice(&stamp.to_be_bytes());
                    socket.send_to(&buf[..32], source).unwrap();
                    previous = Some(source);
                }
                let (n, source) = socket.recv_from(&mut buf).unwrap();
                assert_eq!(Some(source), previous);
                let (sent_stamp, request) = decode(&key, DID, &buf[..n]).unwrap();
                stamp += 1;
                assert_eq!(sent_stamp, stamp);
                assert_eq!(request["method"], method);
                assert_eq!(request["params"], params);
                let id = request["id"].as_u64().unwrap();
                assert!((1..=9998).contains(&id));
                if reply.get("_lose_reply") == Some(&Value::Bool(true)) {
                    continue;
                }
                if reply.get("id").is_none() {
                    reply["id"] = json!(id);
                }
                let packet = encode(&key, DID, stamp, &reply).unwrap();
                socket.send_to(&packet, source).unwrap();
            }
            socket
        });
        let outcome = action(&lan);
        let socket = worker.join().unwrap();
        socket.set_nonblocking(true).unwrap();
        assert_eq!(
            socket.recv_from(&mut [0; 64]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        outcome
    }

    #[test]
    fn probe_rejects_unknown_models_before_writes() {
        assert_eq!(using_fake(vec![info(M1)], Lan::probe).unwrap(), M1);
        assert_eq!(using_fake(vec![info(M2)], Lan::probe).unwrap(), M2);
        let err = using_fake(vec![info("zhimi.airpurifier.ma2")], Lan::power_on).unwrap_err();
        assert!(!err.contains("private"));
    }

    #[test]
    fn an_in_flight_pause_or_shutdown_stops_writes_after_verified_reads() {
        using_fake(vec![info(M1), props("off", "favorite", 0)], |lan| {
            assert!(lan.power_on_when(|| false).is_err());
        });
        using_fake(vec![info(M1), props("on", "auto", 3)], |lan| {
            assert!(lan.favorite_when(0, || false).is_err());
        });
    }

    #[test]
    fn startup_turns_on_only_if_needed() {
        using_fake(
            vec![
                info(M1),
                props("off", "auto", 6),
                ack("set_power", json!(["on"])),
                props("on", "auto", 6),
                info(M1),
                props("on", "auto", 6),
                info(M1),
                props("on", "auto", 6),
            ],
            |lan| {
                lan.power_on().unwrap();
                lan.power_on().unwrap();
                assert!(lan.is_on().unwrap());
            },
        );
    }

    #[test]
    fn shutdown_only_sends_explicit_off_and_checks_readback() {
        using_fake(
            vec![info(M1), props("off", "favorite", 4)],
            Lan::power_off_at_shutdown,
        )
        .unwrap();
        using_fake(
            vec![
                info(M2),
                props("on", "favorite", 4),
                ack("set_power", json!(["off"])),
                props("on", "favorite", 4),
                props("off", "favorite", 4),
            ],
            Lan::power_off_at_shutdown,
        )
        .unwrap();
        assert!(using_fake(vec![info("unsupported")], Lan::power_off_at_shutdown).is_err());
        let mut never_off = Vec::new();
        for _ in 0..4 {
            never_off.extend([
                info(M1),
                props("on", "favorite", 4),
                ack("set_power", json!(["off"])),
                props("on", "favorite", 4),
                props("on", "favorite", 4),
                props("on", "favorite", 4),
            ]);
        }
        assert!(using_fake(never_off, Lan::power_off_at_shutdown)
            .unwrap_err()
            .contains("still reports on"));
    }

    #[test]
    fn shutdown_reauthenticates_after_one_lost_handshake() {
        let mut model = info(M1);
        model.2["_lose_first_hello"] = json!(true);
        let mut events = vec![];
        using_fake(
            vec![
                model,
                props("on", "favorite", 0),
                ack("set_power", json!(["off"])),
                props("off", "favorite", 0),
            ],
            |lan| {
                lan.shutdown_until(Instant::now() + Duration::from_secs(4), |s| {
                    events.push(s.to_owned())
                })
            },
        )
        .unwrap();
        assert!(events
            .iter()
            .any(|s| s.contains("attempt=2 stage=authenticate-model")));
    }

    #[test]
    fn shutdown_accepts_a_handshake_slower_than_the_old_250_ms_limit() {
        let mut model = info(M1);
        model.2["_delay_hello_ms"] = json!(380);
        using_fake(
            vec![model, props("off", "favorite", 0)],
            Lan::power_off_at_shutdown,
        )
        .unwrap();
    }

    #[test]
    fn shutdown_lost_off_ack_uses_fresh_verified_read_not_blind_replay() {
        let mut off = ack("set_power", json!(["off"]));
        off.2["_lose_reply"] = json!(true);
        using_fake(
            vec![
                info(M1),
                props("on", "favorite", 0),
                off,
                info(M1),
                props("off", "favorite", 0),
            ],
            Lan::power_off_at_shutdown,
        )
        .unwrap();
    }

    #[test]
    fn shutdown_does_not_claim_success_on_a_silent_network_and_respects_one_deadline() {
        let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut lan = test_lan();
        lan.target = SocketAddrV4::new(Ipv4Addr::LOCALHOST, peer.local_addr().unwrap().port());
        let start = Instant::now();
        let due = start + Duration::from_millis(140);
        let err = lan.shutdown_until(due, |_| {}).unwrap_err();
        assert!(err.contains("handshake"));
        assert!(start.elapsed() < Duration::from_millis(650));
        peer.set_nonblocking(true).unwrap();
        let mut buf = [0u8; 64];
        assert_eq!(peer.recv_from(&mut buf).unwrap().0, 32);
        assert!(peer.recv_from(&mut buf).is_err());
    }

    #[test]
    fn stopped_monitor_cannot_send_after_the_shutdown_fence() {
        let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer.set_nonblocking(true).unwrap();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.connect(peer.local_addr().unwrap()).unwrap();
        let monitor = crate::Monitor::new(false);
        let locked = monitor.send_gate.lock().unwrap();
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let io = IoGuard {
                    timeout: TIMEOUT,
                    deadline: None,
                    gate: Some(&monitor.send_gate),
                    cancelled: Some(&monitor.stop),
                };
                io.send(&socket, b"old monitor packet")
            });
            monitor.cancel();
            assert!(!monitor.fence_sends(Instant::now() + Duration::from_millis(15)));
            drop(locked);
            assert!(monitor.fence_sends(Instant::now() + Duration::from_secs(1)));
            assert!(worker.join().unwrap().is_err());
        });
        assert!(peer.recv_from(&mut [0; 64]).is_err());
    }

    #[test]
    fn temperature_actions_skip_unchanged_settings_and_respect_power_off() {
        using_fake(
            vec![
                info(M2),
                props("on", "auto", 6),
                ack("set_level_favorite", json!([12])),
                props("on", "auto", 12),
                ack("set_mode", json!(["favorite"])),
                props("on", "favorite", 12),
                info(M2),
                props("on", "favorite", 12),
                info(M2),
                props("on", "favorite", 12),
                ack("set_mode", json!(["auto"])),
                props("on", "auto", 12),
                info(M2),
                props("off", "auto", 12),
                info(M2),
                props("off", "auto", 12),
            ],
            |lan| {
                lan.favorite(12).unwrap();
                lan.favorite(12).unwrap();
                lan.auto().unwrap();
                assert_eq!(lan.favorite(17).unwrap_err(), OFF);
                assert_eq!(lan.auto().unwrap_err(), OFF);
            },
        );
    }

    #[test]
    fn refuses_stale_or_interrupted_write_readback() {
        for final_state in [props("on", "auto", 6), props("off", "auto", 17)] {
            let result = using_fake(
                vec![
                    info(M1),
                    props("on", "auto", 6),
                    ack("set_level_favorite", json!([17])),
                    final_state,
                ],
                |lan| lan.favorite(17),
            );
            assert!(result.is_err());
        }
        assert!(using_fake(
            vec![
                info(M1),
                props("off", "auto", 6),
                ack("set_power", json!(["on"])),
                props("off", "auto", 6),
            ],
            Lan::power_on
        )
        .is_err());
        assert!(using_fake(
            vec![
                info(M1),
                props("on", "favorite", 6),
                ack("set_mode", json!(["auto"])),
                props("on", "favorite", 6),
            ],
            Lan::auto
        )
        .is_err());
    }

    #[test]
    fn rejects_bad_ack_or_id_and_does_not_echo_errors() {
        for response in [
            json!({"error":{"code":-30001,"message":"private"}}),
            json!({"result":["private"]}),
            json!({"id":0,"result":["ok"]}),
        ] {
            let error = using_fake(
                vec![
                    info(M1),
                    props("on", "auto", 6),
                    ("set_level_favorite", json!([17]), response),
                ],
                |lan| lan.favorite(17),
            )
            .unwrap_err();
            assert!(!error.contains("private"));
            assert!(!error.contains(TEST_TOKEN));
        }
    }
}
