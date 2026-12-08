//! swiftcloud-cli: test harness for swiftcloud-core (like CoreKitCLI for the Swift engine).
//!
//!   swiftcloud-cli resolve <id>
//!   swiftcloud-cli play <id> [--eq bass-boost] [--seek S] [--null] [--volume V]
//!               --null extras: [--prefer aac_160k|mp3|progressive] [--stall S]
//!               without --null: the Player on the default device, or with
//!               `--sink null` a silent realtime null sink; [--for S] stops after S s
//!   swiftcloud-cli device [id]       open the default output with a silent callback (init
//!                             check); with an id, load + seek it paused on the device
//!   swiftcloud-cli hls-dump <id>     per-segment layout of the picked stream
//!   swiftcloud-cli player-test <id>  drive the Player API against a null output
//!   swiftcloud-cli fixture-gapless [--latency MS]  offline: track boundaries without and with
//!                             the next-track preload (ffmpeg fixtures, loopback server)
//!   swiftcloud-cli fixture-limiter [--volume V]    offline: Bass Boost peaks, limiter off/on
//!   swiftcloud-cli local-null <file> [--tones 220,330] [--dump out.f32]  a local audio file through the decoder into a null
//!                             sink: format, length, level, tone strengths per output channel
//!   swiftcloud-cli textquery | shuffle [--seed N] | parts-unit
//!                             offline: CoreKitCLI's suites of the same names
//!
//! Live, read-only catalog and library checks (fresh in-memory store per run):
//!   swiftcloud-cli sync-likes                full likes sync + unavailable detection, then
//!                                     the cheap head check
//!   swiftcloud-cli search <query> [--category tracks|users|playlists|albums|all]
//!   swiftcloud-cli charts [--kind trending|buzzing] [--genre SLUG] [--all]
//!   swiftcloud-cli feed | home | playlists | library
//!   swiftcloud-cli track-page <id> | user <id> | playlist <id|urn>
//!   swiftcloud-cli auth-check                broker reachable, authorize URL builds
//!   swiftcloud-cli client-id                 scrape soundcloud.com for the current client_id
//!   swiftcloud-cli db-summary [path]  counts in an app database (a read-only scratch copy;
//!                             path, else SWIFTCLOUD_DB, else the app's default)
//!   swiftcloud-cli browser-fake <home>                       fake Firefox/Chrome profiles (SWIFTCLOUD_BROWSER_HOME)
//!   swiftcloud-cli db-fake <path> [--art DIR] [--media-base URL]  a new app database with a made-up library
//!                             (fake.rs; DIR's images as cached artwork)
//!   swiftcloud-cli mock-api [--latency MS] [--no-media] [--url-file PATH] [--log-file PATH]  the made-up
//!                             library as api-v2 on loopback (swiftcloud --api-base)
//!   swiftcloud-cli offline-fixture [--chaos] [--progressive]  offline: downloads end to end
//!                             (Mac app file layout, decode back, re-sign, restart,
//!                             gapless playback with the network gone)
//!   swiftcloud-cli offline [id] [--progressive] [--keep DIR]  live: download one track (default
//!                             the first liked) into a scratch folder and check the file
//!
//! Self-update (`swiftcloud_core::update`, docs/UPDATES.md):
//!   swiftcloud-cli update-keygen <private-key-file>   a new release key (private half to the
//!                             file, owner-only; the public half printed)
//!   swiftcloud-cli update-manifest --version V --base-url URL --out DIR [--key FILE]
//!               [--notes FILE] [--page URL] [--date YYYY-MM-DD] --asset platform:format:path …
//!                             latest.json + latest.json.sig (key: SWIFTCLOUD_UPDATE_KEY or --key)
//!   swiftcloud-cli update-check [--feed URL] [--current V] [--format F]   live, read-only
//!
//! Token: env SWIFTCLOUD_TOKEN, else recon/oauth_token.txt (searched upwards from
//! the working directory). It is only ever sent to api-v2, never printed.

mod db_cmds;
mod fake;
mod fixture_cmds;
mod local_cmds;
mod mock_cmds;
mod net_cmds;
mod null;
mod offline_cmds;
mod player_cmds;
mod suite_cmds;
mod update_cmds;

use std::process::ExitCode;
use std::sync::Arc;

use swiftcloud_core::api::ApiClient;
use swiftcloud_core::eq::EqPreset;
use swiftcloud_core::stream::StreamResolver;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!(
            "usage: swiftcloud-cli resolve <id> | play <id> [--eq NAME] [--seek S] [--null] | device | player-test <id> \
             | fixture-gapless [--latency MS] | fixture-limiter [--volume V] | local-null <file> [--tones F,F] [--dump F] | textquery | shuffle [--seed N] \
             | parts-unit | sync-likes | search <q> \
             | charts [--all] | feed | home | playlists | library | track-page <id> | user <id> \
             | playlist <id|urn> | auth-check | client-id | db-summary [path] | browser-fake <home> | db-fake <path> [--art DIR] \
             | mock-api [--latency MS] [--no-media] [--url-file PATH] [--log-file PATH] [--port N] \
             | offline-fixture [--chaos] [--progressive] | offline [id] [--progressive] [--keep DIR] \
             | update-keygen <file> | update-manifest --version V --base-url URL --out DIR --asset P:F:PATH… \
             | update-check [--feed URL] [--current V] [--format F]"
        );
        return ExitCode::from(2);
    };
    let result = match cmd {
        "resolve" => track_id(&args).and_then(resolve),
        "play" => track_id(&args).and_then(|id| {
            let eq = match flag(&args, "--eq") {
                Some(name) => Some(EqPreset::built_in_named(&name).ok_or(format!("unknown preset {name}"))?),
                None => None,
            };
            let seek =
                flag(&args, "--seek").map(|s| s.parse::<f64>().map_err(|_| "bad --seek".to_string())).transpose()?;
            let volume = flag(&args, "--volume")
                .map(|s| s.parse::<f32>().map_err(|_| "bad --volume".to_string()))
                .transpose()?;
            if args.iter().any(|a| a == "--null") {
                let opts = null::Options {
                    prefer: flag(&args, "--prefer"),
                    stall: flag(&args, "--stall").and_then(|s| s.parse().ok()),
                };
                null::run(&resolver(), id, eq, seek, opts)
            } else {
                let realtime_null = flag(&args, "--sink").as_deref() == Some("null");
                let limit = flag(&args, "--for").and_then(|s| s.parse().ok());
                player_cmds::play(
                    resolver().client().clone(),
                    id,
                    eq,
                    seek,
                    volume.unwrap_or(1.0),
                    realtime_null,
                    limit,
                )
            }
        }),
        "device" => player_cmds::device(client(), args.get(1).and_then(|s| s.parse().ok())),
        "hls-dump" => track_id(&args).and_then(hls_dump),
        "player-test" => track_id(&args).and_then(|id| player_cmds::player_test(resolver().client().clone(), id)),
        "fixture-gapless" => fixture_cmds::gapless(flag(&args, "--latency").and_then(|s| s.parse().ok()).unwrap_or(80)),
        "fixture-limiter" => fixture_cmds::limiter(flag(&args, "--volume").and_then(|s| s.parse().ok()).unwrap_or(1.0)),
        "local-null" => match args.get(1).filter(|a| !a.starts_with("--")) {
            Some(file) => {
                let tones: Vec<f64> = flag(&args, "--tones")
                    .map(|t| t.split(',').filter_map(|f| f.trim().parse().ok()).collect())
                    .unwrap_or_default();
                let dump = flag(&args, "--dump");
                local_cmds::run(std::path::Path::new(file), &tones, dump.as_deref().map(std::path::Path::new))
            }
            None => Err("expected an audio file".to_string()),
        },
        "textquery" => suite_cmds::textquery(),
        "shuffle" => suite_cmds::shuffle(flag(&args, "--seed").and_then(|s| s.parse().ok())),
        "parts-unit" => suite_cmds::parts_unit(),
        "sync-likes" => net_cmds::sync_likes(),
        "search" => {
            let words: Vec<&str> = args[1..]
                .iter()
                .enumerate()
                .filter(|(i, a)| !a.starts_with("--") && (*i == 0 || args[*i] != "--category"))
                .map(|(_, a)| a.as_str())
                .collect();
            if words.is_empty() {
                Err("expected a query".to_string())
            } else {
                net_cmds::search(&words.join(" "), flag(&args, "--category").as_deref().unwrap_or("tracks"))
            }
        }
        "charts" => net_cmds::charts(
            flag(&args, "--kind").as_deref().unwrap_or("trending"),
            flag(&args, "--genre").as_deref().unwrap_or("all-genres"),
            args.iter().any(|a| a == "--all"),
        ),
        "feed" => net_cmds::feed(),
        "home" => net_cmds::home(),
        "playlists" => net_cmds::playlists(),
        "library" => net_cmds::library(),
        "track-page" => track_id(&args).and_then(net_cmds::track_page),
        "user" => {
            args.get(1).and_then(|s| s.parse().ok()).ok_or("expected a user id".to_string()).and_then(net_cmds::user)
        }
        "playlist" => {
            args.get(1).ok_or("expected a playlist id or urn".to_string()).and_then(|a| net_cmds::playlist(a))
        }
        "auth-check" => net_cmds::auth_check(),
        "client-id" => net_cmds::client_id(),
        "browser-fake" => match args.get(1) {
            Some(home) => {
                swiftcloud_core::browser::write_fake_profiles(std::path::Path::new(home), "mock-browser-token")
                    .map(|()| println!("fake Firefox and Chrome profiles in {home} (SWIFTCLOUD_BROWSER_HOME={home})"))
            }
            None => Err("expected a folder for the fake browser profiles".to_string()),
        },
        "db-summary" => db_cmds::summary(args.get(1).map(std::path::PathBuf::from)),
        "scrobble-meta" => match args.get(1) {
            Some(p) => db_cmds::scrobble_meta(std::path::Path::new(p)),
            None => Err("usage: scrobble-meta <tracks.json>".into()),
        },
        "db-fake" => match args.get(1).filter(|a| !a.starts_with("--")) {
            Some(p) => {
                let art = flag(&args, "--art");
                db_cmds::fake(
                    std::path::Path::new(p),
                    art.as_deref().map(std::path::Path::new),
                    flag(&args, "--media-base").as_deref(),
                )
            }
            None => Err("expected a path for the new database".to_string()),
        },
        "mock-api" => mock_cmds::serve(
            flag(&args, "--latency").and_then(|s| s.parse().ok()).unwrap_or(0),
            !args.iter().any(|a| a == "--no-media"),
            flag(&args, "--url-file").map(std::path::PathBuf::from),
            flag(&args, "--log-file").map(std::path::PathBuf::from),
            flag(&args, "--port").and_then(|s| s.parse().ok()).unwrap_or(0),
        ),
        "offline-fixture" => {
            offline_cmds::fixture(args.iter().any(|a| a == "--chaos"), args.iter().any(|a| a == "--progressive"))
        }
        "offline" => offline_cmds::live(
            client(),
            args.get(1).and_then(|s| s.parse().ok()),
            args.iter().any(|a| a == "--progressive"),
            flag(&args, "--keep").map(std::path::PathBuf::from),
        ),
        "update-keygen" => match args.get(1).filter(|a| !a.starts_with("--")) {
            Some(p) => update_cmds::keygen(std::path::Path::new(p)),
            None => Err("expected a file for the private key".to_string()),
        },
        "update-manifest" => match (flag(&args, "--version"), flag(&args, "--base-url"), flag(&args, "--out")) {
            (Some(version), Some(base_url), Some(out)) => update_cmds::manifest(update_cmds::ManifestArgs {
                version,
                base_url,
                out: out.into(),
                key_file: flag(&args, "--key"),
                notes: flag(&args, "--notes").map(std::path::PathBuf::from),
                page: flag(&args, "--page"),
                date: flag(&args, "--date"),
                assets: flags(&args, "--asset"),
            }),
            _ => Err("expected --version, --base-url and --out".to_string()),
        },
        "update-check" => update_cmds::check(flag(&args, "--feed"), flag(&args, "--current"), flag(&args, "--format")),
        other => Err(format!("unknown command {other}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn track_id(args: &[String]) -> Result<i64, String> {
    args.get(1).and_then(|s| s.parse().ok()).ok_or_else(|| "expected a track id".to_string())
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// Every value of a flag that may repeat.
fn flags(args: &[String], name: &str) -> Vec<String> {
    args.windows(2).filter(|w| w[0] == name).map(|w| w[1].clone()).collect()
}

pub fn client() -> Arc<ApiClient> {
    let mut c = ApiClient::new(token());
    if let Ok(id) = std::env::var("SWIFTCLOUD_CLIENT_ID") {
        if !id.is_empty() {
            c = c.with_client_id(&id);
        }
    }
    Arc::new(c)
}

pub fn resolver() -> Arc<StreamResolver> {
    Arc::new(StreamResolver::new(client()))
}

fn resolve(id: i64) -> Result<(), String> {
    let r = resolver();
    let t = r.client().track(id).map_err(|e| e.to_string())?;
    println!("{} — {}", t.title, t.artist.as_deref().unwrap_or("?"));
    println!(
        "  duration {:.3} s (stream {:.3} s), policy {}",
        t.duration_ms as f64 / 1000.0,
        t.stream_duration_ms as f64 / 1000.0,
        t.policy.as_deref().unwrap_or("-")
    );
    for tr in &t.transcodings {
        let tag = if !tr.is_plain() {
            "encrypted"
        } else if tr.is_decodable() {
            "ok"
        } else {
            "unsupported codec"
        };
        println!("  [{tag}] {}", tr.label());
    }
    let s = r.stream(&t).map_err(|e| e.to_string())?;
    let host = url_host(&s.url);
    let lifetime = s
        .policy_expiry
        .and_then(|e| e.duration_since(std::time::SystemTime::now()).ok())
        .map(|d| format!("{:.0} s", d.as_secs_f64()))
        .unwrap_or_else(|| "unknown".into());
    println!("picked {} → {host} (signed, valid for {lifetime})", s.transcoding.label());
    Ok(())
}

/// Per-segment layout of the picked stream (no URLs printed): #EXTINF vs real
/// frame counts and timestamps.
fn hls_dump(id: i64) -> Result<(), String> {
    use swiftcloud_core::{hls, mp3, mp4};
    let r = resolver();
    let t = r.client().track(id).map_err(|e| e.to_string())?;
    let s = r.stream(&t).map_err(|e| e.to_string())?;
    let agent = r.client().agent().clone();
    let p = hls::media_playlist(&agent, &s.url).map_err(|e| e.to_string())?;
    println!("{} segments, init {}", p.segments.len(), p.init_url.is_some());
    let init = match &p.init_url {
        Some(u) => {
            Some(mp4::parse_init(&hls::fetch(&agent, u, None).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?)
        }
        None => None,
    };
    if let Some(i) = &init {
        println!(
            "init: timescale {} rate {} ch {} priming {} aot {} asc {:02x?}",
            i.timescale, i.sample_rate, i.channels, i.priming, i.object_type, i.audio_specific_config
        );
    }
    let mut est = 0.0;
    let mut real = 0u64;
    let n = p.segments.len();
    for (i, seg) in p.segments.iter().enumerate() {
        if i > 3 && i + 3 < n {
            est += seg.duration;
            continue;
        }
        let b = hls::fetch(&agent, &seg.url, seg.range).map_err(|e| e.to_string())?;
        if init.is_some() {
            let f = mp4::parse_fragment(&b).map_err(|e| e.to_string())?;
            println!(
                "  #{i}: extinf {:.6} est start {est:.6} | tfdt {:?} samples {} dur {} ({} bytes)",
                seg.duration,
                f.base_decode_time,
                f.sizes.len(),
                f.total_duration(),
                b.len()
            );
        } else {
            let id3 = mp3::id3_len(&b);
            let ts = id3.and_then(|l| mp3::id3_transport_timestamp(&b[..l]));
            let mut sp = mp3::FrameSplitter::default();
            sp.push(&b);
            let (mut frames, mut samples) = (0, 0u64);
            while let Some((h, _, _)) = sp.next_frame(true) {
                frames += 1;
                samples += u64::from(h.samples);
            }
            println!("  #{i}: extinf {:.6} est start {est:.6} (real so far {real}) | id3 {:?} ts90k {:?} ({:?} s) frames {frames} samples {samples}", seg.duration, id3, ts, ts.map(|t| t as f64 / 90000.0));
            real += samples;
        }
        est += seg.duration;
    }
    Ok(())
}

/// Host of a signed URL (the URL itself is a short-lived credential: not printed).
pub fn url_host(url: &str) -> String {
    url.split("://").nth(1).and_then(|r| r.split('/').next()).unwrap_or("?").to_string()
}

fn token() -> Option<String> {
    if let Ok(t) = std::env::var("SWIFTCLOUD_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t.trim().to_string());
        }
    }
    let mut dir = std::env::current_dir().ok();
    while let Some(d) = dir {
        if let Ok(s) = std::fs::read_to_string(d.join("recon/oauth_token.txt")) {
            let t = s.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
        dir = d.parent().map(|p| p.to_path_buf());
    }
    None
}
