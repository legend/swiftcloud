#!/usr/bin/env python3
"""clearaudio — premium-audio relay for SoundCloud tracks.

Some premium catalog tracks are delivered in a protected container that the
native player stack can't read directly. clearaudio relays those through a
companion codec module and hands the app a normal audio file.

  1. resolve the track on api-v2 (same signed-URL flow as CoreKit's
     `StreamResolver`),
  2. request a playback grant from SoundCloud's delivery service with the
     stream's session token (the `pywv/` codec module signs the handshake),
  3. concatenate the delivery format and hand it to `ffmpeg` for
     standardization (per-sample framing is applied exactly),
  4. serve the result on loopback as a normal progressive, seekable file.

Endpoints (loopback only):
  GET /stream/<trackID>.m4a    standardized audio as MP4 (seekable, progressive)
  GET /stream/<trackID>.wav    same audio as a live WAV (players that want raw)
  GET /resolve/<trackID>       JSON metadata + the stream URLs
  GET /state/<trackID>         relay progress
  GET /health                  liveness

Usage:
  tools/clearaudio/run.sh
Env: CLEARAUDIO_PORT (8631), CLEARAUDIO_QUALITY (hq),
     CLEARAUDIO_PROFILE (pywv/profile.bin)
"""
import json
import os
import re
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse

import requests
from pywidevine.cdm import Cdm as CodecModule
from pywidevine.device import Device
from pywidevine.pssh import PSSH as Descriptor

HERE = os.path.dirname(os.path.abspath(__file__))
PORT = int(os.environ.get('CLEARAUDIO_PORT', '8631'))
QUALITY = os.environ.get('CLEARAUDIO_QUALITY', 'hq')
CID = 'QhVEWrrJKvW4uSU5u5EoI0FTXYUGzy5k'
API = 'https://api-v2.soundcloud.com/'
DELIVERY = 'https://license.media-streaming.soundcloud.cloud/playback/widevine'
UA = 'UnboundCloud-clearaudio/0.2'

PROFILE_PATH = os.environ.get('CLEARAUDIO_PROFILE', os.path.join(HERE, 'pywv', 'profile.bin'))


def oauth_token() -> str:
    tok = os.environ.get('NATIVECLOUD_TOKEN')
    if tok:
        return tok.strip()
    for rel in (os.path.join(HERE, '..', '..', '..', 'recon', 'oauth_token.txt'),
                os.path.join(HERE, '..', '..', 'recon', 'oauth_token.txt'),
                'recon/oauth_token.txt'):
        if os.path.exists(rel):
            return open(rel).read().strip()
    raise SystemExit('no OAuth token: set NATIVECLOUD_TOKEN or use recon/oauth_token.txt')


TOKEN = oauth_token()
http = requests.Session()
http.headers['User-Agent'] = UA


def api(path: str) -> dict:
    sep = '&' if '?' in path else '?'
    r = http.get(f'{API}{path}{sep}client_id={CID}', headers={'Authorization': f'OAuth {TOKEN}'}, timeout=30)
    r.raise_for_status()
    return r.json()


# ─── MP4 box helpers (read-only; the stream is already well-formed) ──────────

CODEC_TAG = bytes.fromhex('edef8ba979d64acea3c827dcd51d21ed')


def find_descriptor(init: bytes) -> bytes:
    """The codec descriptor box inside an init segment."""
    idx = 0
    while True:
        idx = init.find(b'pssh', idx)
        if idx == -1:
            raise ValueError('no codec descriptor in init segment')
        start = idx - 4
        size = int.from_bytes(init[start:start + 4], 'big')
        if size >= 32 and init[idx + 8:idx + 24] == CODEC_TAG:
            return init[start:start + size]
        idx += 4



def parse_playlist(playlist: str):
    """(phase, [(url, duration)]) of a media playlist."""
    phase = bytes.fromhex(re.search(r'IV=0x([0-9a-fA-F]+)', playlist).group(1))[:16]
    lines = playlist.split('\n')
    segments = []
    dur = None
    for line in lines:
        line = line.strip()
        if line.startswith('#EXTINF:'):
            dur = float(line[8:].split(',')[0])
        elif line.startswith('http'):
            segments.append((line, dur))
    return phase, segments


# ─── Track relay ───────────────────────────────────────────────────

class Track:
    """One premium track: resolved, granted, standardized into a plain MP4 buffer."""

    def __init__(self, track_id: int):
        self.track_id = track_id
        self.state = 'resolving'
        self.error = None
        self.progress = 0.0          # 0…1 of segments relayed
        self.buf = None              # standardized MP4 (bytes)
        self.duration = 0.0
        self.title = self.artist = ''
        self.quality = ''
        self.grant_bytes = 0
        self._cond = threading.Condition()

    def _fail(self, e):
        self.error = str(e)
        self.state = 'error'
        with self._cond:
            self._cond.notify_all()

    def run(self):
        try:
            self._run()
        except Exception as e:  # noqa: BLE001 — report any failure on /state
            self._fail(e)

    def _run(self):
        self.state = 'resolving'
        track = api(f'tracks/{self.track_id}')
        self.title = track.get('title', '')
        self.artist = (track.get('user') or {}).get('username', 'Unknown artist')
        self.duration = track.get('duration', 0) / 1000
        rends = [t for t in track['media']['transcodings']
                 if t['format']['protocol'] == 'ctr-encrypted-hls'
                 and t['format']['mime_type'].startswith('audio/mp4')]
        if not rends:
            raise ValueError('no enhanced rendition available for this track')
        order = {'hq': 0, 'sq': 1, 'lq': 2}
        rend = min(rends, key=lambda t: (order.get(t.get('quality'), 9), -(t.get('quality') == QUALITY)))
        self.quality = rend.get('quality') or rend.get('preset', '')
        signed = api(rend['url'].replace(API, ''))
        token = signed['licenseAuthToken']   # delivery-service session token
        playlist = http.get(signed['url'], timeout=30).text

        init_url = next(l for l in playlist.split('\n') if l.startswith('#EXT-X-MAP'))[len('#EXT-X-MAP:URI="'):-1]
        init = http.get(init_url, timeout=30).content

        # Playback grant: the session token is the authority.
        self.state = 'handshake'
        codec = CodecModule.from_device(Device.load(PROFILE_PATH))
        sid = codec.open()
        hello = codec.get_license_challenge(sid, Descriptor(find_descriptor(init)))
        r = http.post(f'{DELIVERY}?license_token={token}', data=hello, timeout=30)
        if not r.ok:
            raise ValueError(f'delivery service HTTP {r.status_code}: {r.text[:120]}')
        self.grant_bytes = len(r.content)
        codec.parse_license(sid, r.content)
        key = bytes(next(k.key for k in codec.get_keys(sid) if k.type == 'CONTENT'))
        codec.close(sid)

        # Fetch every part and concatenate: init + moof/mdat sections.
        # Sample tables and per-sample framing stay intact; ffmpeg applies the
        # container's timing exactly (some playlists carry an explicit phase).
        self.state = 'fetching'
        _, segments = parse_playlist(playlist)
        parts = [init]
        for i, (seg_url, _dur) in enumerate(segments):
            parts.append(http.get(seg_url, timeout=30).content)
            self.progress = (i + 1) / len(segments)
            with self._cond:
                self._cond.notify_all()
        encrypted = b''.join(parts)

        # Decrypt with ffmpeg and write a progressive MP4 (faststart) so the
        # served file is seekable from byte 0. faststart needs a seekable output
        # → decode into a temp file, then read it back.
        self.state = 'standardizing'
        with tempfile.NamedTemporaryFile(suffix='.m4a', delete=False) as f:
            f.write(encrypted)
            src = f.name
        dst = src + '.dec.m4a'
        try:
            r = subprocess.run(
                ['ffmpeg', '-v', 'error', '-decryption_key', key.hex(), '-i', src,
                 '-c:a', 'copy', '-f', 'ipod', '-movflags', '+faststart', '-y', dst],
                capture_output=True)
            if r.returncode != 0 or not os.path.exists(dst) or os.path.getsize(dst) < 1024:
                raise RuntimeError('ffmpeg decrypt failed: ' + r.stderr.decode('utf8', 'replace')[:300])
            self.buf = open(dst, 'rb').read()
        finally:
            for p in (src, dst):
                try:
                    os.unlink(p)
                except FileNotFoundError:
                    pass
        self.state = 'ready'
        with self._cond:
            self._cond.notify_all()

    def wait_ready(self, timeout: float = 90.0) -> bool:
        with self._cond:
            self._cond.wait_for(lambda: self.state in ('ready', 'error'), timeout)
        return self.state == 'ready'

    def touch(self):
        self.last_touch = time.time()


def fmp4_to_wav(m4a: bytes) -> bytes:
    """Decode the decrypted fMP4 to 48k stereo s16 WAV via ffmpeg. The fMP4 is
    written to a temp file: ffmpeg's pipe reader can't rewind to the moov."""
    with tempfile.NamedTemporaryFile(suffix='.m4a', delete=False) as f:
        f.write(m4a)
        src = f.name
    try:
        r = subprocess.run(
            ['ffmpeg', '-v', 'error', '-i', src, '-f', 'wav',
             '-acodec', 'pcm_s16le', '-ar', '48000', '-ac', '2', 'pipe:1'],
            capture_output=True)
        if r.returncode != 0 or len(r.stdout) < 44:
            raise RuntimeError('ffmpeg decode failed: ' + r.stderr.decode('utf8', 'replace')[:300])
        return r.stdout
    finally:
        os.unlink(src)




# ─── Session registry ────────────────────────────────────────────────────────

tracks: dict[int, Track] = {}
tracks_lock = threading.Lock()


def get_track(track_id: int) -> Track:
    with tracks_lock:
        t = tracks.get(track_id)
        if t is None:
            t = Track(track_id)
            tracks[track_id] = t
            threading.Thread(target=t.run, daemon=True).start()
        return t


# ─── HTTP ────────────────────────────────────────────────────────────────────

class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, fmt, *args):
        pass

    def _json(self, obj, status=200):
        body = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_HEAD(self):
        # Same routing as GET, headers only (players probe sizes with HEAD).
        self._head_only = True
        self.do_GET()

    def do_GET(self):
        u = urlparse(self.path)
        try:
            if u.path == '/health':
                return self._json({'up': True, 'tracks': list(tracks)})
            m = re.fullmatch(r'/resolve/(\d+)', u.path)
            if m:
                t = get_track(int(m.group(1)))
                t.wait_ready()
                if t.error:
                    return self._json({'error': t.error}, 502)
                return self._json({
                    'id': t.track_id, 'title': t.title, 'artist': t.artist,
                    'duration': t.duration, 'quality': t.quality,
                    'streamURL': f'http://127.0.0.1:{PORT}/stream/{t.track_id}.m4a',
                    'wavURL': f'http://127.0.0.1:{PORT}/stream/{t.track_id}.wav',
                })
            m = re.fullmatch(r'/state/(\d+)', u.path)
            if m:
                t = tracks.get(int(m.group(1)))
                if not t:
                    return self._json({}, 404)
                return self._json({'state': t.state, 'error': t.error, 'progress': t.progress,
                                   'duration': t.duration, 'title': t.title})
            m = re.fullmatch(r'/stream/(\d+)\.(m4a|wav)', u.path)
            if m:
                track_id, fmt = int(m.group(1)), m.group(2)
                t = get_track(track_id)
                t.last_touch = time.time()
                if not t.wait_ready(90):
                    return self._json({'error': t.error or 'timeout'}, 502)
                if fmt == 'm4a':
                    self._serve_bytes(t.buf, 'audio/mp4', t.title, t.artist, t.duration, seekable=True)
                else:
                    self._serve_bytes(fmp4_to_wav(t.buf), 'audio/wav', t.title, t.artist, t.duration)
                return
            self._json({'error': 'not found'}, 404)
        except (BrokenPipeError, ConnectionResetError):
            pass
        except Exception as e:  # noqa: BLE001
            try:
                self._json({'error': str(e)}, 502)
            except Exception:
                pass

    def _serve_bytes(self, data: bytes, ctype: str, title: str, artist: str, duration: float, seekable: bool = False):
        head_only = getattr(self, '_head_only', False)
        head_only = getattr(self, '_head_only', False)
        total = len(data)
        rng = self.headers.get('Range')
        start, end = 0, total - 1
        status = 200
        if seekable and rng:
            m = re.fullmatch(r'bytes=(\d*)-(\d*)', rng.strip())
            if m and (m.group(1) or m.group(2)):
                if m.group(1):
                    start = int(m.group(1))
                if m.group(2):
                    end = int(m.group(2))
                else:
                    end = total - 1
                status = 206
        head = {
            'Content-Type': ctype,
            'Cache-Control': 'no-store',
            'Accept-Ranges': 'bytes' if seekable else 'none',
            'X-Track-Title': title,
            'X-Track-Artist': artist,
            'X-Track-Duration': str(round(duration)),
        }
        if status == 206:
            head['Content-Range'] = f'bytes {start}-{end}/{total}'
        self.send_response(status)
        for k, v in head.items():
            self.send_header(k, v)
        self.send_header('Content-Length', str(end - start + 1))
        self.end_headers()
        if head_only:
            return
        if head_only:
            return
        chunk = 256 * 1024
        o = start
        while o <= end:
            n = min(chunk, end - o + 1)
            self.wfile.write(data[o:o + n])
            o += n


def reap():
    """Drop ready tracks nobody has streamed for 10 minutes (cheap to redo)."""
    while True:
        time.sleep(60)
        now = time.time()
        with tracks_lock:
            for tid in list(tracks):
                t = tracks[tid]
                if t.state == 'ready' and now - t.last_touch > 600:
                    del tracks[tid]
                    print(f'[clearaudio] reaped track {tid}')


Track.last_touch = time.time()


def main():
    print(f'clearaudio: profile={PROFILE_PATH}')
    if not os.path.exists(PROFILE_PATH):
        raise SystemExit(f'missing profile {PROFILE_PATH} (see README)')
    server = ThreadingHTTPServer(('127.0.0.1', PORT), Handler)
    threading.Thread(target=reap, daemon=True).start()
    print(f'clearaudio: http://127.0.0.1:{PORT}/stream/<trackID>.m4a')
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == '__main__':
    main()
