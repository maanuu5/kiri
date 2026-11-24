use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

/// Embedded retro 8-bit PCM WAV bytes for subtle cat alert chirp.
const MEOW_WAV: &[u8] = include_bytes!("../assets/sfx/meow.wav");
/// Embedded retro 8-bit PCM WAV bytes for paw impact swat/snip sound.
const BAP_WAV: &[u8] = include_bytes!("../assets/sfx/bap.wav");

/// Plays the subtle cat alert chirp asynchronously from embedded memory.
pub fn play_meow(enabled: bool) {
    if enabled {
        play_wav_bytes(MEOW_WAV);
    }
}

/// Plays the paw swat / snip sound asynchronously from embedded memory.
pub fn play_bap(enabled: bool) {
    if enabled {
        play_wav_bytes(BAP_WAV);
    }
}

fn play_wav_bytes(wav: &'static [u8]) {
    unsafe {
        let ptr = wav.as_ptr() as *const u16;
        let _ = PlaySoundW(PCWSTR(ptr), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_embedded_wav_headers() {
        assert!(MEOW_WAV.len() > 44);
        assert_eq!(&MEOW_WAV[0..4], b"RIFF");
        assert_eq!(&MEOW_WAV[8..12], b"WAVE");

        assert!(BAP_WAV.len() > 44);
        assert_eq!(&BAP_WAV[0..4], b"RIFF");
        assert_eq!(&BAP_WAV[8..12], b"WAVE");
    }
}
