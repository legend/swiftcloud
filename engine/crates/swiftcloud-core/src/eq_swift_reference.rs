// Generated from CoreKit Equalizer.swift (swiftc, engine/tools/eq-reference/run.sh). Do not edit by hand.
#[test]
#[allow(clippy::excessive_precision, clippy::unreadable_literal)]
fn swift_reference() {
    let presets = [EqPreset::base(), EqPreset::bass_boost(), EqPreset::warm(), EqPreset::ambient()];
    let close = |a: f64, b: f64, what: &str| assert!((a - b).abs() <= 1e-12 * b.abs().max(1.0), "{what}: rust {a:e} swift {b:e}");
    close(response_db(&presets[0], 20.0, 44100.0), 0.0, "resp p0 f20 sr44100");
    close(response_db(&presets[0], 65.0, 44100.0), 0.0, "resp p0 f65 sr44100");
    close(response_db(&presets[0], 100.0, 44100.0), 0.0, "resp p0 f100 sr44100");
    close(response_db(&presets[0], 440.0, 44100.0), 0.0, "resp p0 f440 sr44100");
    close(response_db(&presets[0], 1000.0, 44100.0), 0.0, "resp p0 f1000 sr44100");
    close(response_db(&presets[0], 3000.0, 44100.0), 0.0, "resp p0 f3000 sr44100");
    close(response_db(&presets[0], 9000.0, 44100.0), 0.0, "resp p0 f9000 sr44100");
    close(response_db(&presets[0], 15000.0, 44100.0), 0.0, "resp p0 f15000 sr44100");
    close(response_db(&presets[0], 20000.0, 44100.0), 0.0, "resp p0 f20000 sr44100");
    close(response_db(&presets[0], 20.0, 48000.0), 0.0, "resp p0 f20 sr48000");
    close(response_db(&presets[0], 65.0, 48000.0), 0.0, "resp p0 f65 sr48000");
    close(response_db(&presets[0], 100.0, 48000.0), 0.0, "resp p0 f100 sr48000");
    close(response_db(&presets[0], 440.0, 48000.0), 0.0, "resp p0 f440 sr48000");
    close(response_db(&presets[0], 1000.0, 48000.0), 0.0, "resp p0 f1000 sr48000");
    close(response_db(&presets[0], 3000.0, 48000.0), 0.0, "resp p0 f3000 sr48000");
    close(response_db(&presets[0], 9000.0, 48000.0), 0.0, "resp p0 f9000 sr48000");
    close(response_db(&presets[0], 15000.0, 48000.0), 0.0, "resp p0 f15000 sr48000");
    close(response_db(&presets[0], 20000.0, 48000.0), 0.0, "resp p0 f20000 sr48000");
    assert_eq!(presets[0].auto_preamp_db(), -0.0, "auto preamp p0");
    { let mut c = BiquadCascade::new(44_100.0); c.configure(&presets[0]); let mut buf: Vec<f32> = (0..2048).map(|i| ((i as f64 * 0.37).sin() * 0.5 + (i as f64 * 0.011).sin() * 0.4) as f32).collect(); for b in buf.chunks_mut(256) { c.process(b, 1); }
      for (i, v) in [(0, 0.0f32), (1, 0.18520762f32), (255, 0.183130383f32), (256, 0.355380535f32), (1000, -0.725128531f32), (2047, -0.332299203f32)] { assert_eq!(buf[i], v, "dsp p0 sample {i}"); } }
    { let k = coefficients(&presets[1].bands[0], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.0055556177722993, -1.9938039941530752, 0.98833387857439647, -1.9938039941530752, 0.99388949634669554]) { close(a, b, "coef p1 b0 sr44100"); } }
    close(response_db(&presets[1], 20.0, 44100.0), 1.2528454556584825, "resp p1 f20 sr44100");
    close(response_db(&presets[1], 65.0, 44100.0), 9.0000000000000835, "resp p1 f65 sr44100");
    close(response_db(&presets[1], 100.0, 44100.0), 5.4131328361675308, "resp p1 f100 sr44100");
    close(response_db(&presets[1], 440.0, 44100.0), 0.28830399571155307, "resp p1 f440 sr44100");
    close(response_db(&presets[1], 1000.0, 44100.0), 0.055628792523109358, "resp p1 f1000 sr44100");
    close(response_db(&presets[1], 3000.0, 44100.0), 0.0060130669763306666, "resp p1 f3000 sr44100");
    close(response_db(&presets[1], 9000.0, 44100.0), 0.0005084764434500512, "resp p1 f9000 sr44100");
    close(response_db(&presets[1], 15000.0, 44100.0), 8.5423604136270577e-05, "resp p1 f15000 sr44100");
    close(response_db(&presets[1], 20000.0, 44100.0), 6.1271092289437795e-06, "resp p1 f20000 sr44100");
    { let k = coefficients(&presets[1].bands[0], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.0051055025567881, -1.9943123777870411, 0.98927906576597113, -1.9943123777870411, 0.99438456832275923]) { close(a, b, "coef p1 b0 sr48000"); } }
    close(response_db(&presets[1], 20.0, 48000.0), 1.2528479826922254, "resp p1 f20 sr48000");
    close(response_db(&presets[1], 65.0, 48000.0), 9.0000000000001545, "resp p1 f65 sr48000");
    close(response_db(&presets[1], 100.0, 48000.0), 5.4131477667579322, "resp p1 f100 sr48000");
    close(response_db(&presets[1], 440.0, 48000.0), 0.28833282620725698, "resp p1 f440 sr48000");
    close(response_db(&presets[1], 1000.0, 48000.0), 0.055658086163905975, "resp p1 f1000 sr48000");
    close(response_db(&presets[1], 3000.0, 48000.0), 0.0060422395802943703, "resp p1 f3000 sr48000");
    close(response_db(&presets[1], 9000.0, 48000.0), 0.00053546229451126293, "resp p1 f9000 sr48000");
    close(response_db(&presets[1], 15000.0, 48000.0), 0.00010673298634641604, "resp p1 f15000 sr48000");
    close(response_db(&presets[1], 20000.0, 48000.0), 1.7163990708639551e-05, "resp p1 f20000 sr48000");
    assert_eq!(presets[1].auto_preamp_db(), -9.0, "auto preamp p1");
    { let mut c = BiquadCascade::new(44_100.0); c.configure(&presets[1]); let mut buf: Vec<f32> = (0..2048).map(|i| ((i as f64 * 0.37).sin() * 0.5 + (i as f64 * 0.011).sin() * 0.4) as f32).collect(); for b in buf.chunks_mut(256) { c.process(b, 1); }
      for (i, v) in [(0, 0.0f32), (1, 0.18623656f32), (255, 0.326674044f32), (256, 0.497175485f32), (1000, -1.33886707f32), (2047, -0.345230997f32)] { assert_eq!(buf[i], v, "dsp p1 sample {i}"); } }
    { let k = coefficients(&presets[2].bands[0], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.0028732139393914, -1.9882907993964489, 0.98554674781021367, -1.9882907993964489, 0.98841996174960534]) { close(a, b, "coef p2 b0 sr44100"); } }
    { let k = coefficients(&presets[2].bands[1], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([0.99580460143949701, -1.9446758223035467, 0.95129161485524227, -1.9446758223035467, 0.94709621629473906]) { close(a, b, "coef p2 b1 sr44100"); } }
    { let k = coefficients(&presets[2].bands[2], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.0982717893577503, -0.24301281262895971, 0.19787464678725469, -0.12095374531031844, 0.17408736882636383]) { close(a, b, "coef p2 b2 sr44100"); } }
    close(response_db(&presets[2], 20.0, 44100.0), -2.6481286390097143, "resp p2 f20 sr44100");
    close(response_db(&presets[2], 65.0, 44100.0), 0.086985068227109344, "resp p2 f65 sr44100");
    close(response_db(&presets[2], 100.0, 44100.0), -0.041789749070675015, "resp p2 f100 sr44100");
    close(response_db(&presets[2], 440.0, 44100.0), -4.0481729546409193, "resp p2 f440 sr44100");
    close(response_db(&presets[2], 1000.0, 44100.0), -3.1698688828733013, "resp p2 f1000 sr44100");
    close(response_db(&presets[2], 3000.0, 44100.0), -3.0102740391883582, "resp p2 f3000 sr44100");
    close(response_db(&presets[2], 9000.0, 44100.0), -2.4638494836407832, "resp p2 f9000 sr44100");
    close(response_db(&presets[2], 15000.0, 44100.0), -1.5728953009075035, "resp p2 f15000 sr44100");
    close(response_db(&presets[2], 20000.0, 44100.0), -1.5004161195806147, "resp p2 f20000 sr44100");
    { let k = coefficients(&presets[2].bands[0], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.002641016607666, -1.9892467190450298, 0.98671478007791824, -1.9892467190450298, 0.98935579668558404]) { close(a, b, "coef p2 b0 sr48000"); } }
    { let k = coefficients(&presets[2].bands[1], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([0.99613693197892417, -1.9492393674696729, 0.95514995719777374, -1.9492393674696729, 0.95128688917669779]) { close(a, b, "coef p2 b1 sr48000"); } }
    { let k = coefficients(&presets[2].bands[2], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.1047530246872086, -0.39393988843038746, 0.21440034560395521, -0.25808743160633613, 0.18330091346711244]) { close(a, b, "coef p2 b2 sr48000"); } }
    close(response_db(&presets[2], 20.0, 48000.0), -2.6481278142385891, "resp p2 f20 sr48000");
    close(response_db(&presets[2], 65.0, 48000.0), 0.086983404542911327, "resp p2 f65 sr48000");
    close(response_db(&presets[2], 100.0, 48000.0), -0.041795094180343856, "resp p2 f100 sr48000");
    close(response_db(&presets[2], 440.0, 48000.0), -4.0481901511678924, "resp p2 f440 sr48000");
    close(response_db(&presets[2], 1000.0, 48000.0), -3.1699450034992891, "resp p2 f1000 sr48000");
    close(response_db(&presets[2], 3000.0, 48000.0), -3.0095613441796436, "resp p2 f3000 sr48000");
    close(response_db(&presets[2], 9000.0, 48000.0), -2.4533022987654123, "resp p2 f9000 sr48000");
    close(response_db(&presets[2], 15000.0, 48000.0), -1.5977278793339305, "resp p2 f15000 sr48000");
    close(response_db(&presets[2], 20000.0, 48000.0), -1.5027538441750934, "resp p2 f20000 sr48000");
    assert_eq!(presets[2].auto_preamp_db(), -3.5, "auto preamp p2");
    { let mut c = BiquadCascade::new(44_100.0); c.configure(&presets[2]); let mut buf: Vec<f32> = (0..2048).map(|i| ((i as f64 * 0.37).sin() * 0.5 + (i as f64 * 0.011).sin() * 0.4) as f32).collect(); for b in buf.chunks_mut(256) { c.process(b, 1); }
      for (i, v) in [(0, 0.0f32), (1, 0.143809929f32), (255, 0.169133008f32), (256, 0.288469583f32), (1000, -0.63929677f32), (2047, -0.310197532f32)] { assert_eq!(buf[i], v, "dsp p2 sample {i}"); } }
    { let k = coefficients(&presets[3].bands[0], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.0012775217249865, -1.9790453585025614, 0.97804057209752648, -1.9790734054799148, 0.97929004684515963]) { close(a, b, "coef p3 b0 sr44100"); } }
    { let k = coefficients(&presets[3].bands[1], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([0.99363130931147614, -1.9349228978009492, 0.94443806370152805, -1.9349228978009492, 0.93806937301300442]) { close(a, b, "coef p3 b1 sr44100"); } }
    { let k = coefficients(&presets[3].bands[2], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([0.94745939101480803, -1.4377216264734745, 0.63239352766445522, -1.4377216264734745, 0.57985291867926336]) { close(a, b, "coef p3 b2 sr44100"); } }
    { let k = coefficients(&presets[3].bands[3], 44100.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.2656646778364919, -0.57211073813779911, 0.26307934237538189, -0.22373010868200538, 0.18036339075607996]) { close(a, b, "coef p3 b3 sr44100"); } }
    close(response_db(&presets[3], 20.0, 44100.0), -1.5074110098406508, "resp p3 f20 sr44100");
    close(response_db(&presets[3], 65.0, 44100.0), -1.7748637231171376, "resp p3 f65 sr44100");
    close(response_db(&presets[3], 100.0, 44100.0), -2.4495355485498806, "resp p3 f100 sr44100");
    close(response_db(&presets[3], 440.0, 44100.0), -5.4874148915515839, "resp p3 f440 sr44100");
    close(response_db(&presets[3], 1000.0, 44100.0), -4.231782100151964, "resp p3 f1000 sr44100");
    close(response_db(&presets[3], 3000.0, 44100.0), -6.0097799420762463, "resp p3 f3000 sr44100");
    close(response_db(&presets[3], 9000.0, 44100.0), -2.0325353852626664, "resp p3 f9000 sr44100");
    close(response_db(&presets[3], 15000.0, 44100.0), -0.14403494260319327, "resp p3 f15000 sr44100");
    close(response_db(&presets[3], 20000.0, 44100.0), -0.0037612083461922019, "resp p3 f20000 sr44100");
    { let k = coefficients(&presets[3].bands[0], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.0011736698768749, -1.9807498917123965, 0.9798066324826189, -1.9807735861946598, 0.98095660787723038]) { close(a, b, "coef p3 b0 sr48000"); } }
    { let k = coefficients(&presets[3].bands[1], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([0.99413352596226356, -1.9402902947130463, 0.94881951837153711, -1.9402902947130463, 0.94295304433380078]) { close(a, b, "coef p3 b1 sr48000"); } }
    { let k = coefficients(&presets[3].bands[2], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([0.95070032184884445, -1.4835374811745585, 0.65506907661592184, -1.4835374811745585, 0.6057693984647663]) { close(a, b, "coef p3 b2 sr48000"); } }
    { let k = coefficients(&presets[3].bands[3], 48000.0); for (a, b) in [k.b0, k.b1, k.b2, k.a1, k.a2].into_iter().zip([1.2815281129465759, -0.73329397867881085, 0.294741734101229, -0.35030353339594461, 0.1932794017649386]) { close(a, b, "coef p3 b3 sr48000"); } }
    close(response_db(&presets[3], 20.0, 48000.0), -1.5074121180916809, "resp p3 f20 sr48000");
    close(response_db(&presets[3], 65.0, 48000.0), -1.7748768524033234, "resp p3 f65 sr48000");
    close(response_db(&presets[3], 100.0, 48000.0), -2.4495641514197666, "resp p3 f100 sr48000");
    close(response_db(&presets[3], 440.0, 48000.0), -5.4877442280702819, "resp p3 f440 sr48000");
    close(response_db(&presets[3], 1000.0, 48000.0), -4.2335914652381827, "resp p3 f1000 sr48000");
    close(response_db(&presets[3], 3000.0, 48000.0), -6.0074610992795749, "resp p3 f3000 sr48000");
    close(response_db(&presets[3], 9000.0, 48000.0), -2.0467997285240389, "resp p3 f9000 sr48000");
    close(response_db(&presets[3], 15000.0, 48000.0), -0.19374882183268127, "resp p3 f15000 sr48000");
    close(response_db(&presets[3], 20000.0, 48000.0), -0.012730802857479073, "resp p3 f20000 sr48000");
    assert_eq!(presets[3].auto_preamp_db(), -3.5, "auto preamp p3");
    { let mut c = BiquadCascade::new(44_100.0); c.configure(&presets[3]); let mut buf: Vec<f32> = (0..2048).map(|i| ((i as f64 * 0.37).sin() * 0.5 + (i as f64 * 0.011).sin() * 0.4) as f32).collect(); for b in buf.chunks_mut(256) { c.process(b, 1); }
      for (i, v) in [(0, 0.0f32), (1, 0.147678688f32), (255, 0.190458044f32), (256, 0.276340216f32), (1000, -0.472636759f32), (2047, -0.180553123f32)] { assert_eq!(buf[i], v, "dsp p3 sample {i}"); } }
}
