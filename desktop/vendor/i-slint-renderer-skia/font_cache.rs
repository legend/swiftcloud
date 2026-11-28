// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use clru::CLruCache;
use i_slint_common::sharedfontique::HashedBlob;
use i_slint_core::textlayout::sharedparley::{fontique, parley};
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;

const FONT_CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(64).unwrap();

pub struct FontCache {
    font_mgr: skia_safe::FontMgr,
    // Use HashedBlob in key to keep strong reference to font data blob,
    // preventing eviction from fontique's shared cache (see commit 30a03cf).
    // The u64 is a hash of variation settings (0 for base typefaces).
    fonts: CLruCache<(HashedBlob, u32, u64), Option<skia_safe::Typeface>>,
    /// UBC patch: one base typeface per font file, which every variation is cloned from.
    /// Loading each (weight, opsz) from the data again held a 21 MB copy of SF Pro per
    /// variation, ten of them after a minute of use (over 200 MB).
    bases: HashMap<(HashedBlob, u32), Option<skia_safe::Typeface>>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self { font_mgr: skia_safe::FontMgr::new(), fonts: CLruCache::new(FONT_CACHE_CAPACITY), bases: HashMap::new() }
    }
}

impl FontCache {
    pub fn font_with_variations(
        &mut self,
        font: &parley::FontData,
        synthesis: &fontique::Synthesis,
        optical_size: Option<f32>,
    ) -> Option<skia_safe::Typeface> {
        // UBC patch: the optical size axis follows the point size, like the shaping side.
        let mut variation_settings: Vec<(i_slint_common::sharedfontique::skrifa::Tag, f32)> =
            synthesis.variation_settings().to_vec();
        if let Some(opsz) = optical_size {
            variation_settings.push((i_slint_common::sharedfontique::skrifa::Tag::new(b"opsz"), opsz));
        }
        let variation_settings = variation_settings.as_slice();

        let mut variations_hash = 0u64;
        if !variation_settings.is_empty() {
            let mut hasher = DefaultHasher::new();
            for &(tag, value) in variation_settings {
                tag.to_be_bytes().hash(&mut hasher);
                value.to_bits().hash(&mut hasher);
            }
            variations_hash = hasher.finish();
        }

        let key = (font.data.clone().into(), font.index, variations_hash);

        if let Some(cached) = self.fonts.get(&key) {
            return cached.clone();
        }

        let base_key = (font.data.clone().into(), font.index);
        let mut typeface = match self.bases.get(&base_key) {
            Some(base) => base.clone(),
            None => {
                let base = self.load_typeface_internal(font);
                self.bases.insert(base_key, base.clone());
                base
            }
        };

        if !variation_settings.is_empty() {
            typeface = typeface.and_then(|base| {
                let coords: Vec<skia_safe::font_arguments::variation_position::Coordinate> = variation_settings
                    .iter()
                    .map(|&(tag, value)| skia_safe::font_arguments::variation_position::Coordinate {
                        axis: skia_safe::FourByteTag::new(u32::from_be_bytes(tag.to_be_bytes())),
                        value,
                    })
                    .collect();
                let position = skia_safe::font_arguments::VariationPosition { coordinates: &coords };
                let args = skia_safe::FontArguments::new().set_variation_design_position(position);
                base.clone_with_arguments(&args).or(Some(base))
            });
        }

        self.fonts.put(key, typeface.clone());
        typeface
    }

    fn load_typeface_internal(&self, font: &parley::FontData) -> Option<skia_safe::Typeface> {
        // UBC patch: Skia reads the font where fontique keeps it instead of a copy. The blob
        // is never released (a leaked reference), so the bytes outlive every typeface made
        // from them, which may sit in Skia's glyph caches beyond this cache.
        std::mem::forget(font.data.clone());
        // SAFETY: the bytes live as long as the process (the reference leaked above).
        let data = unsafe { skia_safe::Data::new_bytes(font.data.as_ref()) };
        let typeface = self.font_mgr.new_from_data(data, if font.index > 0 { Some(font.index as _) } else { None });

        // Due to  https://issues.skia.org/issues/310510989, fonts from true type collections
        // with an index > 0 fail to load on macOS. As a workaround, we manually extract the font from the
        // collection and load it as a single font.
        #[cfg(target_vendor = "apple")]
        if font.index > 0
            && typeface.is_none()
            && let Some(typeface) = read_fonts::CollectionRef::new(font.data.as_ref())
                .ok()
                .and_then(|ttc| ttc.get(font.index).ok())
                .map(|ttf| write_fonts::FontBuilder::new().copy_missing_tables(ttf).build())
                .and_then(|new_ttf| self.font_mgr.new_from_data(skia_safe::Data::new_copy(&new_ttf), None))
        {
            return Some(typeface);
        }

        typeface
    }
}

thread_local! {
    pub static FONT_CACHE: RefCell<FontCache> = RefCell::new(Default::default())
}
