//! VirtIO-Vsock (`DeviceID = 19`) stream transport + Android Ranchu `qemu_pipe`
//! multiplexer (`port 5000` ping RST, `port 5001` `qemud:boot-properties`,
//! `qemud:adb` <-> host TCP `127.0.0.1:5555` bridge, `QemuMiscPipe`).
//!
//! Enables zero-driver, native Windows `adb connect 127.0.0.1:5555` / `adb shell`
//! and dynamic Android `qemu-props` configuration straight into Android 14/15.

use super::queue::{collect_readable, writable_capacity, write_to_writable};
use super::{DEVICE_ID_VSOCK, VirtQueue, VirtioDevice};
use crate::memory::GuestMemory;
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};

pub const HOST_CID: u64 = 2;
pub const GUEST_CID: u64 = 3;

// Android Ranchu vsock ports (verified from `qemu-props` / `libqemu_pipe` disassembly):
//   5000 (0x1388) = active `qemu_pipe` service multiplexer (`qemud:boot-properties`, `qemud:adb`, `QemuMiscPipe`)
//   5001 (0x1389) = `kVsockPingPort` (must return RST to prove vsock transport is alive)
const PORT_QEMU_PIPE: u32 = 5000;
const PORT_VSOCK_PING: u32 = 5001;
const PORT_GUEST_ADBD_VSOCK: u32 = 5555;

// VirtIO-Vsock header constants (44 bytes).
const HDR_LEN: usize = 44;
const VSOCK_TYPE_STREAM: u16 = 1;

const OP_REQUEST: u16 = 1;
const OP_RESPONSE: u16 = 2;
const OP_RST: u16 = 3;
const OP_SHUTDOWN: u16 = 4;
const OP_RW: u16 = 5;
const OP_CREDIT_UPDATE: u16 = 6;
const OP_CREDIT_REQUEST: u16 = 7;

const HOST_BUF_ALLOC: u32 = 256 * 1024;
const MAX_RX_QUEUE_PKTS: usize = 512;
const MAX_RX_CHUNK_BYTES: usize = 4096;
const MAX_CTRL_BUF_BYTES: usize = 4096;
const MAX_TX_PENDING_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
struct VsockPacket {
    src_cid: u64,
    dst_cid: u64,
    src_port: u32,
    dst_port: u32,
    op: u16,
    flags: u32,
    buf_alloc: u32,
    fwd_cnt: u32,
    payload: Vec<u8>,
}

impl VsockPacket {
    fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < HDR_LEN {
            return None;
        }
        let u64le = |o: usize| u64::from_le_bytes(raw[o..o + 8].try_into().unwrap());
        let u32le = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
        let u16le = |o: usize| u16::from_le_bytes(raw[o..o + 2].try_into().unwrap());

        let len = u32le(24) as usize;
        let payload = raw
            .get(HDR_LEN..HDR_LEN + len.min(raw.len().saturating_sub(HDR_LEN)))
            .unwrap_or(&[])
            .to_vec();

        Some(Self {
            src_cid: u64le(0),
            dst_cid: u64le(8),
            src_port: u32le(16),
            dst_port: u32le(20),
            op: u16le(30),
            flags: u32le(32),
            buf_alloc: u32le(36),
            fwd_cnt: u32le(40),
            payload,
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = vec![0u8; HDR_LEN + self.payload.len()];
        out[0..8].copy_from_slice(&self.src_cid.to_le_bytes());
        out[8..16].copy_from_slice(&self.dst_cid.to_le_bytes());
        out[16..20].copy_from_slice(&self.src_port.to_le_bytes());
        out[20..24].copy_from_slice(&self.dst_port.to_le_bytes());
        out[24..28].copy_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out[28..30].copy_from_slice(&VSOCK_TYPE_STREAM.to_le_bytes());
        out[30..32].copy_from_slice(&self.op.to_le_bytes());
        out[32..36].copy_from_slice(&self.flags.to_le_bytes());
        out[36..40].copy_from_slice(&self.buf_alloc.to_le_bytes());
        out[40..44].copy_from_slice(&self.fwd_cnt.to_le_bytes());
        out[HDR_LEN..].copy_from_slice(&self.payload);
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct ConnKey {
    guest_port: u32,
    host_port: u32,
}

enum PipeService {
    /// Waiting for NUL-terminated `"pipe:<service>\0"` header.
    Handshake(Vec<u8>),
    /// `pipe:qemud:boot-properties`
    BootProperties(Vec<u8>),
    /// `pipe:qemud:adb` — waiting for `"accept"`, then waiting for host TCP client, then `"start"`, then streaming.
    AdbWaitingAccept(Vec<u8>),
    AdbWaitingHostTcp,
    AdbWaitingStart {
        stream: TcpStream,
        buf: Vec<u8>,
    },
    /// Host-initiated connection to guest `adbd` listening on `vsock:5555`.
    HostAdbConnecting {
        stream: TcpStream,
    },
    AdbStreaming {
        stream: TcpStream,
        tx_pending: VecDeque<u8>,
    },
    /// `pipe:QemuMiscPipe` or other control pipes.
    MiscPipe,
    /// Ignored/silent pipe (e.g., `qemu-adb-keys`, `qemu-device-state` returning empty).
    NullPipe,
}

struct VsockConn {
    key: ConnKey,
    fwd_cnt: u32,
    peer_buf_alloc: u32,
    peer_fwd_cnt: u32,
    tx_cnt: u32,
    service: PipeService,
}

pub struct VirtioVsock {
    guest_cid: u64,
    adb_port: u16,
    adb_listener: Option<TcpListener>,
    pending_adb_tcp: VecDeque<TcpStream>,
    next_host_port: u32,
    conns: HashMap<ConnKey, VsockConn>,
    rx_queue: VecDeque<VsockPacket>,
    boot_props: Vec<String>,
}

impl VirtioVsock {
    pub fn new(adb_port: u16, width: u32, height: u32) -> Self {
        let adb_listener = TcpListener::bind(("127.0.0.1", adb_port))
            .ok()
            .and_then(|l| {
                l.set_nonblocking(true).ok()?;
                Some(l)
            });

        let boot_props = vec![
            "ro.vendor.hwcomposer.mode=client".to_string(),
            "ro.vendor.hwcomposer.display_finder_mode=drm".to_string(),
            "ro.hardware.vulkan=pastel".to_string(),
            "ro.kernel.qemu.gles=0".to_string(),
            "qemu.sf.lcd_density=240".to_string(),
            "qemu.sf.fake_camera=none".to_string(),
            "qemu.adb.secure=0".to_string(),
            "ro.adb.secure=0".to_string(),
            "dalvik.vm.heapsize=256m".to_string(),
            "vendor.qemu.timezone=UTC".to_string(),
            format!("ro.boot.qemu.display.settings.xml=0,{width},{height},240"),
        ];

        Self {
            guest_cid: GUEST_CID,
            adb_port,
            adb_listener,
            pending_adb_tcp: VecDeque::new(),
            next_host_port: 40_000,
            conns: HashMap::new(),
            rx_queue: VecDeque::with_capacity(128),
            boot_props,
        }
    }

    #[allow(dead_code)]
    pub fn adb_port(&self) -> u16 {
        self.adb_port
    }

    fn enqueue_pkt(
        rx_queue: &mut VecDeque<VsockPacket>,
        key: ConnKey,
        op: u16,
        flags: u32,
        fwd_cnt: u32,
        payload: Vec<u8>,
    ) {
        // Bound host RX queue memory under runaway guest traffic.
        if rx_queue.len() >= MAX_RX_QUEUE_PKTS {
            return;
        }
        rx_queue.push_back(VsockPacket {
            src_cid: HOST_CID,
            dst_cid: GUEST_CID,
            src_port: key.host_port,
            dst_port: key.guest_port,
            op,
            flags,
            buf_alloc: HOST_BUF_ALLOC,
            fwd_cnt,
            payload,
        });
    }

    /// Accept any newly connected Windows `adb.exe` TCP clients and pump active ADB streams.
    pub fn poll_host_io(&mut self) {
        if let Some(ref listener) = self.adb_listener {
            loop {
                match listener.accept() {
                    Ok((stream, _addr)) => {
                        let _ = stream.set_nonblocking(true);
                        let _ = stream.set_nodelay(true);
                        self.pending_adb_tcp.push_back(stream);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }

        // If any host TCP client connected to 127.0.0.1:5555 and no `qemud:adb` guest waiter
        // claimed it, initiate a direct host->guest VirtIO-Vsock stream to guest CID 3 port 5555 (`adbd`).
        let has_qemud_adb_waiter = self
            .conns
            .values()
            .any(|c| matches!(c.service, PipeService::AdbWaitingHostTcp));
        if !has_qemud_adb_waiter {
            while let Some(stream) = self.pending_adb_tcp.pop_front() {
                let host_port = self.next_host_port;
                self.next_host_port = self.next_host_port.wrapping_add(1).max(40_000);
                let key = ConnKey {
                    guest_port: PORT_GUEST_ADBD_VSOCK,
                    host_port,
                };
                self.conns.insert(
                    key,
                    VsockConn {
                        key,
                        fwd_cnt: 0,
                        peer_buf_alloc: 65536,
                        peer_fwd_cnt: 0,
                        tx_cnt: 0,
                        service: PipeService::HostAdbConnecting { stream },
                    },
                );
                Self::enqueue_pkt(&mut self.rx_queue, key, OP_REQUEST, 0, 0, Vec::new());
            }
        }

        let mut closed_keys = Vec::new();
        for (key, conn) in &mut self.conns {
            match &mut conn.service {
                PipeService::AdbWaitingHostTcp => {
                    if let Some(stream) = self.pending_adb_tcp.pop_front() {
                        // Tell Android `adbd` (`transport_qemu.cpp`) that a host ADB client connected!
                        Self::enqueue_pkt(
                            &mut self.rx_queue,
                            *key,
                            OP_RW,
                            0,
                            conn.fwd_cnt,
                            b"ok".to_vec(),
                        );
                        conn.tx_cnt = conn.tx_cnt.wrapping_add(2);
                        conn.service = PipeService::AdbWaitingStart {
                            stream,
                            buf: Vec::new(),
                        };
                    }
                }
                PipeService::AdbStreaming { stream, tx_pending } => {
                    // Flush any host-bound TCP bytes that previously returned WouldBlock.
                    if !flush_tcp_tx(stream, tx_pending) {
                        Self::enqueue_pkt(
                            &mut self.rx_queue,
                            *key,
                            OP_RST,
                            0,
                            conn.fwd_cnt,
                            Vec::new(),
                        );
                        closed_keys.push(*key);
                        continue;
                    }
                    // Never read off the host TCP socket if rx_queue is full, or bytes would be lost!
                    if self.rx_queue.len() >= MAX_RX_QUEUE_PKTS {
                        continue;
                    }
                    let avail_credit = conn
                        .peer_buf_alloc
                        .saturating_sub(conn.tx_cnt.wrapping_sub(conn.peer_fwd_cnt));
                    if avail_credit == 0 {
                        continue;
                    }
                    let mut buf = vec![0u8; (avail_credit as usize).min(MAX_RX_CHUNK_BYTES)];
                    match stream.read(&mut buf) {
                        Ok(0) => {
                            Self::enqueue_pkt(
                                &mut self.rx_queue,
                                *key,
                                OP_SHUTDOWN,
                                3,
                                conn.fwd_cnt,
                                Vec::new(),
                            );
                            closed_keys.push(*key);
                        }
                        Ok(n) => {
                            buf.truncate(n);
                            conn.tx_cnt = conn.tx_cnt.wrapping_add(n as u32);
                            Self::enqueue_pkt(
                                &mut self.rx_queue,
                                *key,
                                OP_RW,
                                0,
                                conn.fwd_cnt,
                                buf,
                            );
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(_) => {
                            Self::enqueue_pkt(
                                &mut self.rx_queue,
                                *key,
                                OP_RST,
                                0,
                                conn.fwd_cnt,
                                Vec::new(),
                            );
                            closed_keys.push(*key);
                        }
                    }
                }
                _ => {}
            }
        }
        for k in closed_keys {
            self.conns.remove(&k);
        }
    }

    fn handle_tx_packet(&mut self, pkt: VsockPacket) {
        if pkt.dst_cid != HOST_CID {
            return;
        }
        let key = ConnKey {
            guest_port: pkt.src_port,
            host_port: pkt.dst_port,
        };

        match pkt.op {
            OP_REQUEST => {
                if pkt.dst_port == PORT_VSOCK_PING {
                    // Android `libqemu_pipe` pings port 5000 and expects RST to confirm vsock works.
                    Self::enqueue_pkt(&mut self.rx_queue, key, OP_RST, 0, 0, Vec::new());
                    return;
                }
                if pkt.dst_port == PORT_QEMU_PIPE {
                    let conn = VsockConn {
                        key,
                        fwd_cnt: 0,
                        peer_buf_alloc: pkt.buf_alloc.max(65536),
                        peer_fwd_cnt: pkt.fwd_cnt,
                        tx_cnt: 0,
                        service: PipeService::Handshake(Vec::with_capacity(64)),
                    };
                    self.conns.insert(key, conn);
                    Self::enqueue_pkt(&mut self.rx_queue, key, OP_RESPONSE, 0, 0, Vec::new());
                } else {
                    Self::enqueue_pkt(&mut self.rx_queue, key, OP_RST, 0, 0, Vec::new());
                }
            }
            OP_RESPONSE => {
                // Guest accepted our host-initiated OP_REQUEST (e.g., `adbd` on guest vsock:5555)!
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.peer_buf_alloc = pkt.buf_alloc.max(65536);
                    conn.peer_fwd_cnt = pkt.fwd_cnt;
                    if let PipeService::HostAdbConnecting { stream } = &conn.service
                        && let Ok(cloned) = stream.try_clone()
                    {
                        conn.service = PipeService::AdbStreaming {
                            stream: cloned,
                            tx_pending: VecDeque::new(),
                        };
                    }
                } else {
                    Self::enqueue_pkt(&mut self.rx_queue, key, OP_RST, 0, 0, Vec::new());
                }
            }
            OP_RW => {
                let mut remove_conn = false;
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.peer_buf_alloc = pkt.buf_alloc.max(conn.peer_buf_alloc);
                    conn.peer_fwd_cnt = pkt.fwd_cnt;
                    conn.fwd_cnt = conn.fwd_cnt.wrapping_add(pkt.payload.len() as u32);

                    let rx = &mut self.rx_queue;
                    let props = &self.boot_props;
                    let pending_tcp = &mut self.pending_adb_tcp;

                    remove_conn = handle_conn_data(conn, &pkt.payload, rx, props, pending_tcp);
                    if !remove_conn && !pkt.payload.is_empty() {
                        // Send credit update so guest never runs out of TX window.
                        Self::enqueue_pkt(rx, key, OP_CREDIT_UPDATE, 0, conn.fwd_cnt, Vec::new());
                    }
                } else {
                    Self::enqueue_pkt(&mut self.rx_queue, key, OP_RST, 0, 0, Vec::new());
                }
                if remove_conn {
                    self.conns.remove(&key);
                }
            }
            OP_CREDIT_REQUEST => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.peer_buf_alloc = pkt.buf_alloc.max(conn.peer_buf_alloc);
                    conn.peer_fwd_cnt = pkt.fwd_cnt;
                    Self::enqueue_pkt(
                        &mut self.rx_queue,
                        key,
                        OP_CREDIT_UPDATE,
                        0,
                        conn.fwd_cnt,
                        Vec::new(),
                    );
                }
            }
            OP_CREDIT_UPDATE => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.peer_buf_alloc = pkt.buf_alloc.max(conn.peer_buf_alloc);
                    conn.peer_fwd_cnt = pkt.fwd_cnt;
                }
            }
            OP_SHUTDOWN => {
                if let Some(conn) = self.conns.remove(&key) {
                    Self::enqueue_pkt(&mut self.rx_queue, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                }
            }
            OP_RST => {
                self.conns.remove(&key);
            }
            _ => {}
        }
    }

    fn drain_rx_to_guest(&mut self, queue: &mut VirtQueue, mem: &mut GuestMemory) -> bool {
        let mut delivered = false;
        while !self.rx_queue.is_empty() {
            let Some(head) = queue.pop_avail(mem) else {
                break;
            };
            let chain = queue.read_chain(head, mem);
            let cap = writable_capacity(&chain);
            if cap < HDR_LEN {
                // Buffer too small to hold even a vsock header: return unused without losing packet.
                queue.push_used(head, 0, mem);
                delivered = true;
                continue;
            }
            let front = self.rx_queue.front_mut().unwrap();
            let max_payload = cap - HDR_LEN;
            if front.op == OP_RW && front.payload.len() > max_payload {
                if max_payload == 0 {
                    queue.push_used(head, 0, mem);
                    delivered = true;
                    continue;
                }
                let remainder = front.payload.split_off(max_payload);
                let encoded = front.encode();
                front.payload = remainder;
                let written = write_to_writable(&chain, &encoded, mem);
                queue.push_used(head, written, mem);
                delivered = true;
            } else {
                let encoded = front.encode();
                let written = write_to_writable(&chain, &encoded, mem);
                queue.push_used(head, written, mem);
                self.rx_queue.pop_front();
                delivered = true;
            }
        }
        delivered
    }
}

/// Non-blocking drain of `tx_pending` into `stream`. Returns `false` only on fatal socket error/EOF.
fn flush_tcp_tx(stream: &mut TcpStream, tx_pending: &mut VecDeque<u8>) -> bool {
    while !tx_pending.is_empty() {
        let (front, _) = tx_pending.as_slices();
        if front.is_empty() {
            tx_pending.make_contiguous();
            continue;
        }
        match stream.write(front) {
            Ok(0) => return false,
            Ok(n) => {
                tx_pending.drain(..n);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}

fn handle_conn_data(
    conn: &mut VsockConn,
    data: &[u8],
    rx: &mut VecDeque<VsockPacket>,
    boot_props: &[String],
    pending_tcp: &mut VecDeque<TcpStream>,
) -> bool {
    let key = conn.key;
    match &mut conn.service {
        PipeService::Handshake(buf) => {
            if buf.len().saturating_add(data.len()) > MAX_CTRL_BUF_BYTES {
                VirtioVsock::enqueue_pkt(rx, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                return true;
            }
            buf.extend_from_slice(data);
            if let Some(nul) = buf.iter().position(|&b| b == 0) {
                let svc = String::from_utf8_lossy(&buf[..nul]).into_owned();
                let leftover = buf[nul + 1..].to_vec();

                if svc == "pipe:qemud:boot-properties" || svc == "pipe:boot-properties" {
                    conn.service = PipeService::BootProperties(Vec::new());
                    if !leftover.is_empty() {
                        return handle_conn_data(conn, &leftover, rx, boot_props, pending_tcp);
                    }
                } else if svc == "pipe:qemud:adb" || svc == "pipe:adb" {
                    conn.service = PipeService::AdbWaitingAccept(Vec::new());
                    if !leftover.is_empty() {
                        return handle_conn_data(conn, &leftover, rx, boot_props, pending_tcp);
                    }
                } else if svc == "pipe:QemuMiscPipe" || svc.contains("MiscPipe") {
                    conn.service = PipeService::MiscPipe;
                    if !leftover.is_empty() {
                        return handle_conn_data(conn, &leftover, rx, boot_props, pending_tcp);
                    }
                } else {
                    // Other optional ranchu services (qemu-adb-keys, qemu-device-state, sensors, etc.)
                    // close cleanly so they don't hang boot.
                    conn.service = PipeService::NullPipe;
                    VirtioVsock::enqueue_pkt(rx, key, OP_SHUTDOWN, 3, conn.fwd_cnt, Vec::new());
                    return true;
                }
            }
            false
        }
        PipeService::BootProperties(buf) => {
            if buf.len().saturating_add(data.len()) > MAX_CTRL_BUF_BYTES {
                VirtioVsock::enqueue_pkt(rx, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                return true;
            }
            buf.extend_from_slice(data);
            // `qemu-props` sends `"0004list"` (or `"list"`).
            if buf.windows(4).any(|w| w == b"list") {
                buf.clear();
                let mut reply = Vec::with_capacity(512);
                for p in boot_props {
                    // qemud framing: 4 lowercase hex digits of length + payload (no NUL inside payload)
                    reply.extend_from_slice(format!("{:04x}{}", p.len(), p).as_bytes());
                }
                // Empty frame terminates the property list.
                reply.extend_from_slice(b"0000");
                conn.tx_cnt = conn.tx_cnt.wrapping_add(reply.len() as u32);
                VirtioVsock::enqueue_pkt(rx, key, OP_RW, 0, conn.fwd_cnt, reply);
                VirtioVsock::enqueue_pkt(rx, key, OP_SHUTDOWN, 3, conn.fwd_cnt, Vec::new());
                return true;
            }
            false
        }
        PipeService::AdbWaitingAccept(buf) => {
            if buf.len().saturating_add(data.len()) > MAX_CTRL_BUF_BYTES {
                VirtioVsock::enqueue_pkt(rx, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                return true;
            }
            buf.extend_from_slice(data);
            if buf.windows(6).any(|w| w == b"accept") {
                if let Some(stream) = pending_tcp.pop_front() {
                    VirtioVsock::enqueue_pkt(rx, key, OP_RW, 0, conn.fwd_cnt, b"ok".to_vec());
                    conn.tx_cnt = conn.tx_cnt.wrapping_add(2);
                    conn.service = PipeService::AdbWaitingStart {
                        stream,
                        buf: Vec::new(),
                    };
                } else {
                    conn.service = PipeService::AdbWaitingHostTcp;
                }
            }
            false
        }
        PipeService::AdbWaitingHostTcp | PipeService::HostAdbConnecting { .. } => false,
        PipeService::AdbWaitingStart { stream, buf } => {
            if buf.len().saturating_add(data.len()) > MAX_CTRL_BUF_BYTES {
                VirtioVsock::enqueue_pkt(rx, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                return true;
            }
            buf.extend_from_slice(data);
            if let Some(pos) = buf.windows(5).position(|w| w == b"start") {
                let extra = buf[pos + 5..].to_vec();
                let owned = stream.try_clone().ok();
                if let Some(mut s) = owned {
                    let mut tx_pending: VecDeque<u8> = extra.into();
                    if !flush_tcp_tx(&mut s, &mut tx_pending) {
                        VirtioVsock::enqueue_pkt(rx, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                        return true;
                    }
                    conn.service = PipeService::AdbStreaming {
                        stream: s,
                        tx_pending,
                    };
                } else {
                    return true;
                }
            }
            false
        }
        PipeService::AdbStreaming { stream, tx_pending } => {
            if !data.is_empty() {
                if tx_pending.len().saturating_add(data.len()) > MAX_TX_PENDING_BYTES {
                    VirtioVsock::enqueue_pkt(rx, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                    return true;
                }
                tx_pending.extend(data);
                if !flush_tcp_tx(stream, tx_pending) {
                    VirtioVsock::enqueue_pkt(rx, key, OP_RST, 0, conn.fwd_cnt, Vec::new());
                    return true;
                }
            }
            false
        }
        PipeService::MiscPipe => {
            // Acknowledge any QemuMiscPipe heartbeat/bootcomplete message with "OK\0".
            if !data.is_empty() {
                let ack = b"OK\0".to_vec();
                conn.tx_cnt = conn.tx_cnt.wrapping_add(ack.len() as u32);
                VirtioVsock::enqueue_pkt(rx, key, OP_RW, 0, conn.fwd_cnt, ack);
            }
            false
        }
        PipeService::NullPipe => true,
    }
}

impl VirtioDevice for VirtioVsock {
    fn device_id(&self) -> u32 {
        DEVICE_ID_VSOCK
    }

    fn features(&self) -> u64 {
        0 // Standard VirtIO 1.1 stream vsock
    }

    fn read_config_bytes(&self, offset: u64, out: &mut [u8]) {
        let cfg = self.guest_cid.to_le_bytes();
        let off = offset as usize;
        for (i, b) in out.iter_mut().enumerate() {
            *b = cfg.get(off + i).copied().unwrap_or(0);
        }
    }

    fn queue_notify(
        &mut self,
        queue_idx: usize,
        queue: &mut VirtQueue,
        mem: &mut GuestMemory,
    ) -> bool {
        match queue_idx {
            // Queue 0 = rx (guest posted receive buffers; also called periodically by VMM pump!)
            0 => {
                self.poll_host_io();
                self.drain_rx_to_guest(queue, mem)
            }
            // Queue 1 = tx (guest sent packets to host)
            1 => {
                let mut completed = false;
                while let Some(head) = queue.pop_avail(mem) {
                    let chain = queue.read_chain(head, mem);
                    let raw = collect_readable(&chain, mem);
                    if let Some(pkt) = VsockPacket::decode(&raw) {
                        self.handle_tx_packet(pkt);
                    }
                    queue.push_used(head, 0, mem);
                    completed = true;
                }
                completed
            }
            // Queue 2 = eventq
            _ => false,
        }
    }
}
