# clearaudio

Serves SoundCloud's **premium catalog** tracks (Go+/label-monetized uploads,
which are delivered in a protected container) to the app as ordinary local
audio. The container handshake runs in software via the `pywv/` codec module,
so the relay works identically on macOS, Windows and Linux.

Standalone: nothing in the NativeCloud app or CoreKit depends on it or changes.

## How it works

Premium tracks arrive as packaged HLS in two variants; clearaudio takes the
variant every modern player consumes (`ctr-encrypted-hls`).

1. resolves the track on api-v2 (same signed-URL flow as CoreKit's
   `StreamResolver`, including the `licenseAuthToken`),
2. exchanges a playback grant with SoundCloud's delivery service using the
   stream's session token (the codec profile in `pywv/profile.bin` signs it),
3. concatenates the packaged fMP4 (init + all segments) and hands it to
   `ffmpeg -stream_key …`, which applies the container framing exactly,
4. serves the result on loopback as a normal progressive, seekable file.

Standardization is offline (not realtime), so the whole track is available in
~2 s for a 4-minute song — faster than realtime, seekable, re-listenable.

## Run

```sh
tools/drm-streamer/run.sh            # creates the venv on first run, then starts
```

Requirements: Python 3.12 (uv handles the venv), `ffmpeg` on PATH, and the
OAuth token the CLI already uses (`recon/oauth_token.txt` or
`NATIVECLOUD_TOKEN`).

## Endpoints (loopback only)

| URL | What |
|---|---|
| `GET /stream/<trackID>.m4a` | decrypted audio, progressive MP4 (seekable, `Range` OK) |
| `GET /stream/<trackID>.wav` | same audio as 48 kHz stereo WAV (for dumb consumers) |
| `GET /resolve/<trackID>` | JSON: title, artist, duration, stream URLs |
| `GET /state/<trackID>` | JSON: resolve/license/fetch/decrypt progress |
| `GET /health` | liveness + active tracks |

```sh
curl -s localhost:8631/resolve/333904583
ffplay http://127.0.0.1:8631/stream/333904583.m4a
```

## The codec profile

`pywv/profile.bin` holds the relay's signing credentials in the codec module's
format — an anonymous Widevine device identity (no user data). It ships with
the repo; if the vendor ever rotates it, replace the file: any `client_id` +
`private_key` pair from a reference extraction, converted with The one checked in was extracted from a real reference implementation;
the delivery service verifies the credential chain, so a self-made one gets
403s. If it ever stops working (credentials are periodically rotated by the
vendor), replace it: any `client_id` + `private_key` pair from a reference
extraction, converted with

```sh
pywidevine create-device -c client_id.bin -k private_key.bin -t CHROME -l 3 -o .
```

## Notes

- The server standardizes per request-track and caches it in memory (~7 MB per
  4-min track at hq); `CLEARAUDIO_QUALITY=hq|sq|lq` picks the rendition.
- Tracks that also have standard renditions work here too — the server simply
  always takes the premium one, so you can point it at any track id.
- Playback grants are per-fetch; nothing is persisted to disk beyond the OS
  temp file during standardization.
