//! Host-side WebRTC P2P answerer (webrtc-rs).
//!
//! The web controller is the offerer: it creates the `frames` DataChannel
//! (`ordered:false, maxRetransmits:0`) and sends a `p2p.offer` signalling
//! envelope over the existing WebSocket. This module owns the host
//! `PeerConnection` lifecycle, the `frames` DataChannel, and the ICE trickle
//! plumbing. The session loop (`session.rs`) keeps the WS control/input
//! channel for the whole lifetime and only switches the *binary frame* path
//! to the DataChannel while it is open — any failure falls straight back to
//! the WS relay.
//!
//! Threading: webrtc-rs is async and needs an ambient tokio runtime. The
//! session loop already runs inside `tokio::runtime::Runtime::block_on`
//! (see `main.rs`), so every method here is plain `async` and uses
//! `webrtc::runtime::default_runtime()` (which spawns on tokio). Local ICE
//! candidates and DataChannel state changes are reported back to the session
//! loop through the unbounded `P2pEvent` channel handed to [`HostP2p::new`].

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use bytes::BytesMut;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_H264};
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RtpCodecKind,
};
use rtc::rtp_transceiver::PayloadType;
use rtc::interceptor::Registry;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceCandidateInit, RTCIceServer, RTCPeerConnectionIceEvent, RTCPeerConnectionState,
    RTCSessionDescription,
};
use webrtc::rtp_transceiver::RtpSender;
use webrtc::runtime::{default_runtime, Runtime};

use crate::video::H264Encoder;

/// ICE servers shared with the controller (design contract).
pub const P2P_ICE_SERVERS: [&str; 2] = [
    "stun:stun.cloudflare.com:3478",
    "stun:stun.l.google.com:19302",
];

/// Label of the DataChannel created by the controller.
pub const FRAMES_LABEL: &str = "frames";

/// Failure reasons carried in `p2p.failed` payloads.
pub const REASON_OFFER_INVALID: &str = "offer_invalid";
pub const REASON_ICE_FAILED: &str = "ice_failed";
pub const REASON_NO_SESSION: &str = "no_session";
pub const REASON_BUILD_FAILED: &str = "pc_build_failed";

/// Events pushed from the webrtc callbacks back to the session loop.
#[derive(Debug, Clone)]
pub enum P2pEvent {
    /// A local ICE candidate was gathered; the session loop must send it as
    /// `p2p.ice` (trickle).
    LocalCandidate(RTCIceCandidateInit),
    /// The `frames` DataChannel is open: frames may go over P2P.
    DcOpen,
    /// The `frames` DataChannel closed: frames must go back to the WS relay.
    DcClosed,
    /// The PeerConnection failed; `reason` is a `p2p.failed` reason code.
    Failed(String),
}

/// Extract the H.264 payload types and fmtp lines from the remote offer.
///
/// Browsers advertise several H.264 profiles (e.g. 42001f / 42e01f) with
/// dynamic payload types. webrtc-rs matches codecs by exact payload type and
/// fmtp, so the host must register the codec *as offered* or the answer
/// rejects the video m-line (`m=video 0 ... 0`).
fn offered_h264_codecs(offer_sdp: &str) -> Vec<(PayloadType, String)> {
    let mut out = Vec::new();
    for line in offer_sdp.lines() {
        let Some(rest) = line.trim().strip_prefix("a=rtpmap:") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let Some(pt) = parts.next().and_then(|p| p.parse::<u8>().ok()) else {
            continue;
        };
        let Some(codec) = parts.next() else {
            continue;
        };
        if !codec.eq_ignore_ascii_case("H264/90000") {
            continue;
        }
        let prefix = format!("a=fmtp:{pt} ");
        let fmtp = offer_sdp
            .lines()
            .find_map(|l| l.trim().strip_prefix(&prefix).map(str::to_string))
            .unwrap_or_default();
        if out.iter().all(|(p, _): &(PayloadType, String)| *p != pt) {
            out.push((pt, fmtp));
        }
    }
    // Prefer packetization-mode=1 (FU-A), which is what the encoder emits.
    out.sort_by_key(|(_, fmtp)| !fmtp.contains("packetization-mode=1"));
    out
}

/// Where the next binary frame is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRoute {
    DataChannel,
    Relay,
}

/// Frames go over the DataChannel only while it is open; everything else (no
/// channel yet, closing, closed, or a failed DC send) falls back to WS.
pub fn choose_route(dc_open: bool) -> FrameRoute {
    if dc_open {
        FrameRoute::DataChannel
    } else {
        FrameRoute::Relay
    }
}

// ---------------------------------------------------------------------------
// Pure signalling payload helpers (unit-tested)
// ---------------------------------------------------------------------------

/// Extract the offer SDP from a `p2p.offer` payload.
///
/// Expected shape: `{ "session_id": "...", "sdp": { "type": "offer", "sdp": "..." } }`.
pub fn parse_offer_sdp(payload: &Value) -> Result<String, &'static str> {
    let sdp = payload.get("sdp").ok_or(REASON_OFFER_INVALID)?;
    let ty = sdp.get("type").and_then(Value::as_str).unwrap_or("");
    if ty != "offer" {
        return Err(REASON_OFFER_INVALID);
    }
    let text = sdp.get("sdp").and_then(Value::as_str).unwrap_or("");
    if text.trim().is_empty() {
        return Err(REASON_OFFER_INVALID);
    }
    Ok(text.to_string())
}

/// Extract a remote ICE candidate from a `p2p.ice` payload.
///
/// `candidate: null` (end-of-candidates) or an empty candidate string yields
/// `Ok(None)` — nothing to add. A malformed candidate object is `Err`.
pub fn parse_ice_candidate(payload: &Value) -> Result<Option<RTCIceCandidateInit>, &'static str> {
    match payload.get("candidate") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let init: RTCIceCandidateInit =
                serde_json::from_value(v.clone()).map_err(|_| "ice_invalid")?;
            if init.candidate.trim().is_empty() {
                return Ok(None);
            }
            Ok(Some(init))
        }
    }
}

/// `p2p.answer` payload (host -> controller).
pub fn answer_payload(session_id: &str, answer_sdp: &str) -> Value {
    json!({
        "session_id": session_id,
        "sdp": { "type": "answer", "sdp": answer_sdp },
    })
}

/// `p2p.ice` payload (host -> controller) for one local candidate.
pub fn ice_payload(session_id: &str, candidate: &RTCIceCandidateInit) -> Value {
    json!({ "session_id": session_id, "candidate": candidate })
}

/// `p2p.failed` payload.
pub fn failed_payload(session_id: &str, reason: &str) -> Value {
    json!({ "session_id": session_id, "reason": reason })
}

// ---------------------------------------------------------------------------
// webrtc-rs handler
// ---------------------------------------------------------------------------

struct HostHandler {
    events: mpsc::UnboundedSender<P2pEvent>,
    runtime: Arc<dyn Runtime>,
    dc_slot: Arc<StdMutex<Option<Arc<dyn DataChannel>>>>,
    dc_open: Arc<AtomicBool>,
    dc_frames: Arc<AtomicU64>,
    connected: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    /// `a=mid:` of the remote (browser) offer's m-line. Chrome rejects an
    /// `addIceCandidate` whose `sdpMid` is empty and does not match any
    /// m-line ("timeout" P2P failures), so host candidates carry this mid.
    remote_mid: Arc<StdMutex<Option<String>>>,
}

#[async_trait]
impl PeerConnectionEventHandler for HostHandler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        match event.candidate.to_json() {
            Ok(mut init) if !init.candidate.trim().is_empty() => {
                // webrtc-rs emits sdpMid "" for local candidates; replace it
                // with the remote offer's mid (browsers validate it).
                let mid = self.remote_mid.lock().ok().and_then(|g| g.clone());
                init.sdp_mid = match mid {
                    Some(m) if !m.is_empty() => Some(m),
                    _ => None,
                };
                // A candidate with neither sdpMid nor sdpMLineIndex is rejected
                // by browsers (TypeError); the session has a single m-line.
                if init.sdp_mline_index.is_none() {
                    init.sdp_mline_index = Some(0);
                }
                let _ = self.events.send(P2pEvent::LocalCandidate(init));
            }
            _ => {}
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        self.connected
            .store(state == RTCPeerConnectionState::Connected, Ordering::Release);
        if state == RTCPeerConnectionState::Failed && !self.failed.swap(true, Ordering::AcqRel) {
            self.dc_open.store(false, Ordering::Release);
            let _ = self.events.send(P2pEvent::Failed(REASON_ICE_FAILED.to_string()));
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        // Must not block here (it would stall the peer-connection driver):
        // hand the channel to a spawned task that polls its events.
        let events = self.events.clone();
        let slot = self.dc_slot.clone();
        let open = self.dc_open.clone();
        let frames = self.dc_frames.clone();
        self.runtime.spawn(Box::pin(async move {
            let label = dc.label().await.unwrap_or_default();
            if label != FRAMES_LABEL {
                crate::logger::info(&format!(
                    "p2p: ignoring data channel '{}' (expected '{}')",
                    label, FRAMES_LABEL
                ));
                let _ = dc.close().await;
                return;
            }
            let mut was_open = false;
            loop {
                match dc.poll().await {
                    Some(DataChannelEvent::OnOpen) => {
                        if let Ok(mut g) = slot.lock() {
                            *g = Some(dc.clone());
                        }
                        open.store(true, Ordering::Release);
                        was_open = true;
                        let _ = events.send(P2pEvent::DcOpen);
                    }
                    Some(DataChannelEvent::OnClosing) | Some(DataChannelEvent::OnClose) => break,
                    // Controller -> host frames are not consumed on this path.
                    Some(DataChannelEvent::OnMessage(_)) => {}
                    Some(_) => {}
                    None => break,
                }
            }
            open.store(false, Ordering::Release);
            if let Ok(mut g) = slot.lock() {
                *g = None;
            }
            let _ = frames;
            if was_open {
                let _ = events.send(P2pEvent::DcClosed);
            }
        }));
    }
}

// ---------------------------------------------------------------------------
// HostP2p
// ---------------------------------------------------------------------------

struct P2pInner {
    pc: Arc<dyn PeerConnection>,
    dc_slot: Arc<StdMutex<Option<Arc<dyn DataChannel>>>>,
    dc_open: Arc<AtomicBool>,
    dc_frames: Arc<AtomicU64>,
    connected: Arc<AtomicBool>,
    video_failed: Arc<AtomicBool>,
    video: Option<HostVideo>,
}

struct HostVideo {
    track: Arc<TrackLocalStaticSample>,
    ssrc: u32,
    payload_type: PayloadType,
    encoder: StdMutex<Option<H264Encoder>>,
    sent: AtomicU64,
}

fn random_ssrc() -> u32 {
    let mut b = [0u8; 4];
    if getrandom::getrandom(&mut b).is_ok() {
        let v = u32::from_le_bytes(b);
        if v != 0 {
            return v;
        }
    }
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(1))
        | 1
}

impl P2pInner {
    async fn shutdown(&self) {
        let dc = self.dc_slot.lock().ok().and_then(|mut g| g.take());
        self.dc_open.store(false, Ordering::Release);
        if let Some(dc) = dc {
            let _ = dc.close().await;
        }
        let _ = self.pc.close().await;
    }
}

/// Host-side P2P answerer for one session.
///
/// Lifecycle: `new(events_tx)` → `handle_offer(sdp)` (builds the
/// PeerConnection and returns the answer SDP) → `add_ice_candidate(..)` for
/// each remote `p2p.ice` → `send_frame(..)` while `dc_open()` → `close()`.
/// Dropping the value also schedules a close on the current tokio runtime.
pub struct HostP2p {
    events_tx: mpsc::UnboundedSender<P2pEvent>,
    inner: Option<Arc<P2pInner>>,
}

impl HostP2p {
    /// Create an idle handle; no PeerConnection exists until `handle_offer`.
    pub fn new(events_tx: mpsc::UnboundedSender<P2pEvent>) -> Self {
        Self {
            events_tx,
            inner: None,
        }
    }

    /// Apply a remote offer and produce the local answer SDP.
    ///
    /// Any previous PeerConnection is closed first (a re-offer replaces it).
    /// On failure the half-built PeerConnection is torn down and `Err(reason)`
    /// is returned; the caller answers with `p2p.failed`.
    pub async fn handle_offer(&mut self, offer_sdp: &str) -> Result<String, &'static str> {
        self.close().await;

        let runtime = default_runtime().ok_or(REASON_BUILD_FAILED)?;
        let dc_slot: Arc<StdMutex<Option<Arc<dyn DataChannel>>>> = Arc::new(StdMutex::new(None));
        let dc_open = Arc::new(AtomicBool::new(false));
        let dc_frames = Arc::new(AtomicU64::new(0));
        let connected = Arc::new(AtomicBool::new(false));
        let video_failed = Arc::new(AtomicBool::new(false));
        let remote_mid: Arc<StdMutex<Option<String>>> = Arc::new(StdMutex::new(
            offer_sdp
                .lines()
                .find_map(|l| l.trim().strip_prefix("a=mid:"))
                .map(|m| m.trim().to_string()),
        ));

        let handler = Arc::new(HostHandler {
            events: self.events_tx.clone(),
            runtime: runtime.clone(),
            dc_slot: dc_slot.clone(),
            dc_open: dc_open.clone(),
            dc_frames: dc_frames.clone(),
            connected: connected.clone(),
            failed: Arc::new(AtomicBool::new(false)),
            remote_mid,
        });

        let ice_servers: Vec<RTCIceServer> = P2P_ICE_SERVERS
            .iter()
            .map(|url| RTCIceServer {
                urls: vec![(*url).to_string()],
                ..Default::default()
            })
            .collect();
        let config = RTCConfigurationBuilder::new()
            .with_ice_servers(ice_servers)
            .build();

        let mut media_engine = MediaEngine::default();
        let mut video_codec: Option<RTCRtpCodecParameters> = None;
        for (pt, fmtp) in offered_h264_codecs(offer_sdp) {
            let codec = RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90_000,
                    channels: 0,
                    sdp_fmtp_line: fmtp,
                    rtcp_feedback: vec![],
                },
                payload_type: pt,
                ..Default::default()
            };
            if media_engine
                .register_codec(codec.clone(), RtpCodecKind::Video)
                .is_ok()
                && video_codec.is_none()
            {
                video_codec = Some(codec);
            }
        }
        let registry = register_default_interceptors(Registry::new(), &mut media_engine)
            .map_err(|_| REASON_BUILD_FAILED)?;

        let pc: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_configuration(config)
                .with_media_engine(media_engine)
                .with_interceptor_registry(registry)
                .with_handler(handler)
                .with_runtime(runtime)
                .with_udp_addrs(vec!["0.0.0.0:0".to_owned()])
                .build()
                .await
                .map_err(|_| REASON_BUILD_FAILED)?,
        );

        // The controller advertises `m=video recvonly`; only then answer
        // with our H.264 media track. Older controllers stay DC/JPEG-only.
        //
        // webrtc-rs expects a local track to be added *before* the remote
        // offer is applied, so create_answer() can pair it with the remote
        // recvonly m-line (same order as the upstream play-from-disk example).
        let mut video_slot: Option<HostVideo> = None;
        if offer_sdp.lines().any(|l| l.starts_with("m=video")) && video_codec.is_some() {
            let video_codec = video_codec.as_ref().expect("checked above");
            let ssrc = random_ssrc();
            let track: Arc<TrackLocalStaticSample> = Arc::new(
                TrackLocalStaticSample::new(
                    std::time::Instant::now(),
                    MediaStreamTrack::new(
                        format!("deskfabric-video-{ssrc}"),
                        format!("deskfabric-video-track-{ssrc}"),
                        "deskfabric-screen".to_string(),
                        RtpCodecKind::Video,
                        vec![RTCRtpEncodingParameters {
                            rtp_coding_parameters: RTCRtpCodingParameters {
                                ssrc: Some(ssrc),
                                ..Default::default()
                            },
                            codec: video_codec.rtp_codec.clone(),
                            ..Default::default()
                        }],
                    ),
                )
                .map_err(|_| REASON_BUILD_FAILED)?,
            );
            let sender = pc
                .add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
                .await
                .map_err(|_| REASON_BUILD_FAILED)?;
            let payload_type = sender
                .get_parameters()
                .await
                .ok()
                .and_then(|p| p.rtp_parameters.codecs.first().map(|c| c.payload_type))
                .ok_or(REASON_BUILD_FAILED)?;
            video_slot = Some(HostVideo {
                track,
                ssrc,
                payload_type,
                encoder: StdMutex::new(None),
                sent: AtomicU64::new(0),
            });
        }

        let result: Result<String, &'static str> = async {
            let offer = RTCSessionDescription::offer(offer_sdp.to_string())
                .map_err(|_| REASON_OFFER_INVALID)?;
            pc.set_remote_description(offer)
                .await
                .map_err(|_| REASON_OFFER_INVALID)?;
            let answer = pc
                .create_answer(None)
                .await
                .map_err(|_| REASON_OFFER_INVALID)?;
            pc.set_local_description(answer.clone())
                .await
                .map_err(|_| REASON_OFFER_INVALID)?;
            let local = pc.local_description().await.unwrap_or(answer);
            Ok(local.sdp)
        }
        .await;

        match result {
            Ok(sdp) => {
                self.inner = Some(Arc::new(P2pInner {
                    pc,
                    dc_slot,
                    dc_open,
                    dc_frames,
                    connected,
                    video_failed,
                    video: video_slot,
                }));
                Ok(sdp)
            }
            Err(reason) => {
                let _ = pc.close().await;
                Err(reason)
            }
        }
    }

    /// Feed one remote ICE candidate (from `p2p.ice`).
    pub async fn add_ice_candidate(&self, cand: RTCIceCandidateInit) -> Result<(), &'static str> {
        let Some(inner) = self.inner.as_ref() else {
            return Err("no_pc");
        };
        inner
            .pc
            .add_ice_candidate(cand)
            .await
            .map_err(|_| "ice_add_failed")
    }

    /// Whether the `frames` DataChannel is currently open.
    pub fn dc_open(&self) -> bool {
        self.inner
            .as_ref()
            .map(|i| i.dc_open.load(Ordering::Acquire))
            .unwrap_or(false)
    }

    /// Number of frames handed to the DataChannel so far (diagnostics).
    pub fn dc_frames_sent(&self) -> u64 {
        self.inner
            .as_ref()
            .map(|i| i.dc_frames.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// Whether the negotiated H.264 video track is usable for frames.
    pub fn video_ready(&self) -> bool {
        self.inner
            .as_ref()
            .map(|i| {
                i.video.is_some()
                    && i.connected.load(Ordering::Acquire)
                    && !i.video_failed.load(Ordering::Acquire)
            })
            .unwrap_or(false)
    }

    /// Encode one BGRA frame as H.264 and queue it on the WebRTC media track.
    ///
    /// Returns `Some(h264_bytes)` when the sample was queued, `None` when the
    /// caller must keep the JPEG path (no track / not connected / encode or
    /// write error). A write error permanently disables the video path until a
    /// fresh offer, so the session falls back to DataChannel JPEG frames.
    pub async fn send_video(
        &self,
        bgra: &[u8],
        width: usize,
        height: usize,
        fps: u32,
        kbps: u32,
    ) -> Option<usize> {
        let inner = self.inner.as_ref()?;
        if !inner.connected.load(Ordering::Acquire) || inner.video_failed.load(Ordering::Acquire) {
            return None;
        }
        let video = inner.video.as_ref()?;
        let data = {
            let mut guard = match video.encoder.lock() {
                Ok(g) => g,
                Err(_) => return None,
            };
            let needs_new = guard
                .as_ref()
                .map(|e| !e.matches(width, height, fps, kbps))
                .unwrap_or(true);
            if needs_new {
                match H264Encoder::new(width, height, fps, kbps) {
                    Ok(e) => {
                        crate::logger::info(&format!(
                            "p2p: H.264 encoder backend={} hardware={}",
                            e.backend(),
                            e.hardware()
                        ));
                        *guard = Some(e)
                    }
                    Err(e) => {
                        crate::logger::warn(&format!("p2p: H.264 encoder init failed: {e}"));
                        inner.video_failed.store(true, Ordering::Release);
                        return None;
                    }
                }
            }
            match guard.as_mut().map(|e| e.encode_bgra(bgra, width, height)) {
                Some(Ok(d)) => d,
                Some(Err(e)) => {
                    crate::logger::warn(&format!("p2p: H.264 encode failed: {e}"));
                    inner.video_failed.store(true, Ordering::Release);
                    return None;
                }
                None => return None,
            }
        };
        // Async hardware encoders may hold the very first frame back; skip the
        // sample for this capture tick instead of writing an empty access unit.
        if data.is_empty() {
            return Some(0);
        }
        let len = data.len();
        let sample = Sample {
            data: bytes::Bytes::from(data),
            duration: std::time::Duration::from_secs_f64(1.0 / fps.max(1) as f64),
            ..Sample::new(std::time::Instant::now())
        };
        match video
            .track
            .sample_writer(video.ssrc, video.payload_type)
            .write_sample(&sample)
            .await
        {
            Ok(()) => {
                video.sent.fetch_add(1, Ordering::Relaxed);
                Some(len)
            }
            Err(e) => {
                crate::logger::warn(&format!("p2p: video sample write failed: {e}"));
                inner.video_failed.store(true, Ordering::Release);
                None
            }
        }
    }

    /// Try to send one binary frame over the DataChannel.
    ///
    /// Returns `true` when the frame was queued on the DataChannel. Returns
    /// `false` when there is no PeerConnection, the channel is not open, or
    /// the send failed — the caller must then send the frame over the WS
    /// relay (the DC is marked closed so subsequent frames go straight to WS
    /// until a fresh `DcOpen`).
    pub async fn send_frame(&self, frame: &[u8]) -> bool {
        let Some(inner) = self.inner.as_ref() else {
            return false;
        };
        if choose_route(inner.dc_open.load(Ordering::Acquire)) == FrameRoute::Relay {
            return false;
        }
        let dc = inner.dc_slot.lock().ok().and_then(|g| g.clone());
        let Some(dc) = dc else {
            inner.dc_open.store(false, Ordering::Release);
            return false;
        };
        match dc.send(BytesMut::from(frame)).await {
            Ok(()) => {
                inner.dc_frames.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(_) => {
                inner.dc_open.store(false, Ordering::Release);
                false
            }
        }
    }

    /// Close the PeerConnection and the DataChannel (idempotent).
    pub async fn close(&mut self) {
        if let Some(inner) = self.inner.take() {
            inner.shutdown().await;
        }
    }
}

impl Drop for HostP2p {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    inner.shutdown().await;
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Pure-logic unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_payload_parses() {
        let payload = json!({
            "session_id": "s1",
            "sdp": { "type": "offer", "sdp": "v=0\r\n..." }
        });
        assert_eq!(parse_offer_sdp(&payload).unwrap(), "v=0\r\n...");
    }

    #[test]
    fn offer_payload_rejects_bad_shapes() {
        assert_eq!(parse_offer_sdp(&json!({})), Err(REASON_OFFER_INVALID));
        assert_eq!(
            parse_offer_sdp(&json!({"sdp": {"type": "answer", "sdp": "v=0"}})),
            Err(REASON_OFFER_INVALID)
        );
        assert_eq!(
            parse_offer_sdp(&json!({"sdp": {"type": "offer", "sdp": "   "}})),
            Err(REASON_OFFER_INVALID)
        );
        assert_eq!(
            parse_offer_sdp(&json!({"sdp": "v=0"})),
            Err(REASON_OFFER_INVALID)
        );
    }

    #[test]
    fn ice_payload_parses_candidate_and_null() {
        let payload = json!({
            "session_id": "s1",
            "candidate": {
                "candidate": "candidate:1 1 udp 2122260223 192.168.1.2 50000 typ host",
                "sdpMid": "0",
                "sdpMLineIndex": 0,
                "usernameFragment": "abcd"
            }
        });
        let cand = parse_ice_candidate(&payload).unwrap().expect("candidate");
        assert!(cand.candidate.starts_with("candidate:1 1 udp"));
        assert_eq!(cand.sdp_mid.as_deref(), Some("0"));
        assert_eq!(cand.sdp_mline_index, Some(0));
        assert_eq!(cand.username_fragment.as_deref(), Some("abcd"));

        assert!(parse_ice_candidate(&json!({"candidate": null}))
            .unwrap()
            .is_none());
        assert!(parse_ice_candidate(&json!({})).unwrap().is_none());
        assert!(parse_ice_candidate(&json!({"candidate": {"candidate": ""}}))
            .unwrap()
            .is_none());
    }

    #[test]
    fn ice_payload_rejects_malformed_candidate() {
        assert!(parse_ice_candidate(&json!({"candidate": {"sdpMid": "0"}})).is_err());
        assert!(parse_ice_candidate(&json!({"candidate": 42})).is_err());
    }

    #[test]
    fn answer_payload_shape() {
        let p = answer_payload("sess-9", "v=0\r\nanswer");
        assert_eq!(p["session_id"], "sess-9");
        assert_eq!(p["sdp"]["type"], "answer");
        assert_eq!(p["sdp"]["sdp"], "v=0\r\nanswer");
    }

    #[test]
    fn ice_payload_shape_uses_camel_case() {
        let cand = RTCIceCandidateInit {
            candidate: "candidate:1 1 udp 1 1.2.3.4 5 typ host".to_string(),
            sdp_mid: Some("0".to_string()),
            sdp_mline_index: Some(0),
            username_fragment: Some("ufrag".to_string()),
            ..Default::default()
        };
        let p = ice_payload("sess-9", &cand);
        assert_eq!(p["session_id"], "sess-9");
        assert_eq!(p["candidate"]["candidate"], cand.candidate);
        assert_eq!(p["candidate"]["sdpMid"], "0");
        assert_eq!(p["candidate"]["sdpMLineIndex"], 0);
        assert_eq!(p["candidate"]["usernameFragment"], "ufrag");
    }

    #[test]
    fn failed_payload_shape() {
        let p = failed_payload("sess-9", REASON_ICE_FAILED);
        assert_eq!(p["session_id"], "sess-9");
        assert_eq!(p["reason"], "ice_failed");
    }

    #[test]
    fn route_switches_only_on_open() {
        assert_eq!(choose_route(false), FrameRoute::Relay);
        assert_eq!(choose_route(true), FrameRoute::DataChannel);
    }

    #[tokio::test]
    async fn idle_handle_never_sends_over_dc() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut p2p = HostP2p::new(tx);
        assert!(!p2p.dc_open());
        assert!(!p2p.send_frame(b"frame").await);
        assert_eq!(p2p.dc_frames_sent(), 0);
        assert!(p2p
            .add_ice_candidate(RTCIceCandidateInit::default())
            .await
            .is_err());
        p2p.close().await;
    }

    // ---- loopback integration (local only; `cargo test -- --ignored`) ----
    //
    // A real offerer PeerConnection in the same process creates the `frames`
    // DataChannel, offers to HostP2p over the signalling helpers, and the host
    // must accept the channel and deliver a binary frame on it.
    //
    // Both sides bind 0.0.0.0:0 (a loopback-only offerer never connects to the
    // host's per-interface sockets). HostP2p uses the real STUN servers, so
    // this needs LAN/UDP loopback and tolerates STUN being unreachable — the
    // host candidates alone are enough here.

    struct OffererHandler {
        cands: mpsc::UnboundedSender<RTCIceCandidateInit>,
    }

    #[async_trait]
    impl PeerConnectionEventHandler for OffererHandler {
        async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
            if let Ok(init) = event.candidate.to_json() {
                if !init.candidate.trim().is_empty() {
                    let _ = self.cands.send(init);
                }
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "loopback webrtc handshake; local verification only (cargo test --lib -- --ignored)"]
    async fn loopback_offerer_connects_and_host_sends_frame_over_dc() {
        use webrtc::data_channel::RTCDataChannelInit;

        let runtime = default_runtime().expect("tokio runtime");
        let (cand_tx, mut cand_rx) = mpsc::unbounded_channel::<RTCIceCandidateInit>();
        let offerer: Arc<dyn PeerConnection> = Arc::new(
            PeerConnectionBuilder::new()
                .with_configuration(RTCConfigurationBuilder::new().with_ice_servers(vec![]).build())
                .with_handler(Arc::new(OffererHandler { cands: cand_tx }))
                .with_runtime(runtime.clone())
                .with_udp_addrs(vec!["0.0.0.0:0".to_owned()])
                .build()
                .await
                .expect("build offerer"),
        );

        let dc = offerer
            .create_data_channel(
                FRAMES_LABEL,
                Some(RTCDataChannelInit {
                    ordered: false,
                    max_retransmits: Some(0),
                    ..Default::default()
                }),
            )
            .await
            .expect("create data channel");

        let offer = offerer.create_offer(None).await.expect("create offer");
        offerer
            .set_local_description(offer.clone())
            .await
            .expect("set local offer");

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<P2pEvent>();
        let mut host = HostP2p::new(ev_tx);
        let answer_sdp = host.handle_offer(&offer.sdp).await.expect("answer");
        offerer
            .set_remote_description(RTCSessionDescription::answer(answer_sdp).expect("answer sdp"))
            .await
            .expect("set remote answer");

        // Poll the offerer's DataChannel in its own task so no event can be
        // lost to `select!` cancellation.
        let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let dc_poll = dc.clone();
        tokio::spawn(async move {
            while let Some(ev) = dc_poll.poll().await {
                match ev {
                    DataChannelEvent::OnMessage(m) => {
                        let _ = msg_tx.send(m.data.to_vec());
                    }
                    DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
        });

        let mut frame = vec![0x11u8; 24];
        frame.extend_from_slice(b"JPEGPAYLOAD");

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut dc_open = false;
        let mut sent = false;
        let mut got: Option<Vec<u8>> = None;
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(50));
        while tokio::time::Instant::now() < deadline && got.is_none() {
            tokio::select! {
                ev = ev_rx.recv() => match ev {
                    Some(P2pEvent::LocalCandidate(c)) => { let _ = offerer.add_ice_candidate(c).await; }
                    Some(P2pEvent::DcOpen) => dc_open = true,
                    Some(P2pEvent::DcClosed) => dc_open = false,
                    Some(P2pEvent::Failed(r)) => panic!("host peer connection failed: {r}"),
                    None => break,
                },
                c = cand_rx.recv() => {
                    if let Some(c) = c { let _ = host.add_ice_candidate(c).await; }
                }
                m = msg_rx.recv() => {
                    if let Some(m) = m { got = Some(m); }
                }
                _ = tick.tick() => {
                    if dc_open && !sent && host.send_frame(&frame).await { sent = true; }
                }
            }
        }

        assert!(dc_open, "data channel never opened (ICE failed on loopback?)");
        assert_eq!(got.as_deref(), Some(&frame[..]), "frame bytes over the data channel");
        assert_eq!(host.dc_frames_sent(), 1);
        host.close().await;
        let _ = offerer.close().await;
    }
}
