//! The engine's large data files, when the host supplies them at run time.
//!
//! A normal build carries its fonts, hyphenation patterns and the FOGRA39
//! profile inside the binary. A wasm module built with the `external-data`
//! feature leaves the files in [`DataItem::ALL`] out, and the host hands
//! each one over with [`supply`] when a document needs it. [`LEFT_OUT`] says
//! which of the two this build is.
//!
//! The rule such a build keeps: **a render that needed a file it does not
//! have fails, and names the file**. It never returns output drawn with
//! something else. Whoever reads an item calls [`bytes`] (or, for a stand-in
//! that is only maybe read, [`record_missing`] at the moment it is), and the
//! entry point runs the render inside [`watch`], which reports every item
//! recorded. A render keeps going after the first missing item so that one
//! attempt can name as many as possible.
//!
//! The feature does nothing outside wasm32. A wasm module renders on one
//! thread, so a process-wide record belongs to the render that is running; on
//! a native target two renders would mix theirs up.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

/// `true` when this build leaves the [`DataItem`] files out.
pub const LEFT_OUT: bool = cfg!(all(feature = "external-data", target_arch = "wasm32"));

/// Starts the PostScript name of a missing font in an SVG font database.
/// Code that walks every face skips the ones named so: reading their bytes
/// would count as needing the font.
#[doc(hidden)]
pub const STAND_IN_PREFIX: &str = "otisk-missing:";

/// One data file a host can supply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[non_exhaustive]
pub enum DataItem {
    /// Noto Sans Regular, the default font.
    Regular,
    /// Noto Sans Bold, the default font at weight 600 and up.
    Bold,
    /// Noto Sans Hebrew, the fallback for Hebrew text.
    Hebrew,
    /// Noto Sans Arabic, the fallback for Arabic text.
    Arabic,
    /// The variable Noto Sans, used only when CSS names it.
    Variable,
    /// Czech hyphenation patterns.
    HyphenationCs,
    /// German hyphenation patterns.
    HyphenationDe,
    /// British English hyphenation patterns.
    HyphenationEnGb,
    /// US English hyphenation patterns.
    HyphenationEnUs,
    /// French hyphenation patterns.
    HyphenationFr,
    /// The Coated FOGRA39 ICC profile, embedded in a PDF for a CMYK image
    /// that has no profile of its own.
    Fogra39,
}

/// What identifies an item's file: its name, length and FNV-1a 64 digest.
struct Spec {
    name: &'static str,
    len: usize,
    digest: u64,
}

impl DataItem {
    /// Every item, in the order they are reported.
    pub const ALL: [Self; 11] = [
        Self::Regular,
        Self::Bold,
        Self::Hebrew,
        Self::Arabic,
        Self::Variable,
        Self::HyphenationCs,
        Self::HyphenationDe,
        Self::HyphenationEnGb,
        Self::HyphenationEnUs,
        Self::HyphenationFr,
        Self::Fogra39,
    ];

    const fn spec(self) -> Spec {
        let (name, len, digest) = match self {
            Self::Regular => ("noto-sans-regular.ttf", 569_208, 0xae99_b7ce_843c_ff8d),
            Self::Bold => ("noto-sans-bold.ttf", 349_072, 0x569c_57a3_18d1_2ffb),
            Self::Hebrew => ("noto-sans-hebrew.ttf", 26_860, 0xd2c4_e1cb_52c3_acc6),
            Self::Arabic => ("noto-sans-arabic.ttf", 234_892, 0x53bd_0ccb_79e8_247f),
            Self::Variable => ("noto-sans-variable.ttf", 108_064, 0xcd81_9ce9_c8ea_0543),
            Self::HyphenationCs => ("hyphenation-cs.bincode", 44_660, 0xc70e_191d_be7d_c336),
            Self::HyphenationDe => ("hyphenation-de.bincode", 204_040, 0x4a00_8d2a_9d38_f15b),
            Self::HyphenationEnGb => ("hyphenation-en-gb.bincode", 48_093, 0xce04_c1c7_f89f_ec4c),
            Self::HyphenationEnUs => ("hyphenation-en-us.bincode", 90_932, 0x37fd_a581_a6c1_90e3),
            Self::HyphenationFr => ("hyphenation-fr.bincode", 7_430, 0x6e84_a9e3_edc5_f831),
            Self::Fogra39 => ("fogra39.icc", 1_052_612, 0x479f_2a30_e2fe_7afa),
        };
        Spec { name, len, digest }
    }

    /// The item's name, which is also its file name in the npm package.
    #[must_use]
    pub const fn name(self) -> &'static str {
        self.spec().name
    }

    /// The item called `name`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|item| item.name() == name)
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }

    /// Why `bytes` are not this item's file, if they are not.
    ///
    /// The digest covers mix-ups and damage in transit (another version's
    /// file, a truncated download, an HTML error page). It is not a defence
    /// against someone who picks the bytes: whoever serves the data also
    /// serves the module.
    fn check(self, bytes: &[u8]) -> Result<(), SupplyError> {
        let spec = self.spec();
        if bytes.len() != spec.len {
            return Err(SupplyError::WrongLength {
                name: spec.name,
                expected: spec.len,
                actual: bytes.len(),
            });
        }
        if fnv1a(bytes) != spec.digest {
            return Err(SupplyError::WrongContent { name: spec.name });
        }
        Ok(())
    }
}

/// Why [`supply`] refused a file.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SupplyError {
    /// No item has this name.
    #[error("unknown data file \"{0}\"")]
    UnknownName(String),
    /// The file is not as long as the one this build was made with.
    #[error(
        "data file \"{name}\" has {actual} bytes instead of {expected}: \
         it is incomplete, or not the file from this version of the package"
    )]
    WrongLength {
        /// The item's name.
        name: &'static str,
        /// The length of the right file.
        expected: usize,
        /// The length of the file supplied.
        actual: usize,
    },
    /// The file has the right length and other content.
    #[error(
        "data file \"{name}\" has unexpected content: \
         it is damaged, or not the file from this version of the package"
    )]
    WrongContent {
        /// The item's name.
        name: &'static str,
    },
}

static SUPPLIED: [OnceLock<&'static [u8]>; DataItem::ALL.len()] =
    [const { OnceLock::new() }; DataItem::ALL.len()];

/// Items recorded since the innermost [`watch`] began, one bit each.
static MISSING: AtomicU32 = AtomicU32::new(0);

/// How many times a stand-in was read, ever. See [`missing_reads`].
static MISSING_READS: AtomicU32 = AtomicU32::new(0);

/// Hand over the file called `name`. It is checked first, and kept for the
/// rest of the process. Supplying an item again changes nothing.
///
/// # Errors
///
/// [`SupplyError`] when no item has that name or `bytes` are not its file.
/// The item then stays as it was.
pub fn supply(name: &str, bytes: &[u8]) -> Result<(), SupplyError> {
    let item =
        DataItem::from_name(name).ok_or_else(|| SupplyError::UnknownName(name.to_owned()))?;
    item.check(bytes)?;
    // Kept for the whole process, like the data of a build that carries it:
    // at most one copy per item.
    SUPPLIED[item as usize].get_or_init(|| Box::leak(bytes.to_vec().into_boxed_slice()));
    Ok(())
}

/// The bytes of `item`: `bundled` in a build that carries its data,
/// otherwise what the host supplied, or `None` when it has not yet. `None`
/// is not recorded; a caller about to use the item calls [`record_missing`].
#[doc(hidden)]
#[must_use]
#[inline]
pub fn bytes(item: DataItem, bundled: &'static [u8]) -> Option<&'static [u8]> {
    if LEFT_OUT {
        SUPPLIED[item as usize].get().copied()
    } else {
        Some(bundled)
    }
}

/// Note that the running render needed `item` and did not have it.
#[doc(hidden)]
pub fn record_missing(item: DataItem) {
    MISSING.fetch_or(item.bit(), Ordering::Relaxed);
    count_stand_in_read();
}

/// Note that a stand-in was read, for [`missing_reads`] only. For a render
/// that has already failed and cannot tell whether it needed the item.
#[doc(hidden)]
pub fn count_stand_in_read() {
    MISSING_READS.fetch_add(1, Ordering::Relaxed);
}

/// `true` once the running render has recorded a missing item. It can no
/// longer succeed, so from then on a wrong guess about what else it needs
/// costs a download or a retry, never a wrong page.
#[doc(hidden)]
#[must_use]
#[inline]
pub fn any_missing() -> bool {
    LEFT_OUT && MISSING.load(Ordering::Relaxed) != 0
}

/// A counter that moves whenever a stand-in is read, recorded or not. A cache
/// compares it around a computation to learn whether the result was made with
/// one.
#[doc(hidden)]
#[must_use]
pub fn missing_reads() -> u32 {
    MISSING_READS.load(Ordering::Relaxed)
}

/// Run a render and return its result with every item it recorded missing.
/// The result must be thrown away unless that list is empty.
///
/// A render started from inside `run` (a host's asset callback can do that)
/// has its own record and leaves this one as it was.
pub fn watch<T>(run: impl FnOnce() -> T) -> (T, Vec<DataItem>) {
    let outer = MISSING.swap(0, Ordering::Relaxed);
    let result = run();
    let missing = MISSING.swap(outer, Ordering::Relaxed);
    let items = DataItem::ALL
        .into_iter()
        .filter(|item| missing & item.bit() != 0)
        .collect();
    (result, items)
}

/// FNV-1a, 64 bit.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The file in the repository behind each item.
    fn source(item: DataItem) -> Vec<u8> {
        let path = match item {
            DataItem::Regular => "otisk-text/assets/font.ttf",
            DataItem::Bold => "otisk-text/assets/font-bold.ttf",
            DataItem::Hebrew => "otisk-text/assets/NotoSansHebrew-Regular.ttf",
            DataItem::Arabic => "otisk-text/assets/NotoSansArabic-Regular.ttf",
            DataItem::Variable => "otisk-text/assets/NotoSans-VariableFont_wdth_wght.ttf",
            DataItem::HyphenationCs => "otisk-text/assets/hyphenation/cs.standard.bincode",
            DataItem::HyphenationDe => "otisk-text/assets/hyphenation/de-1996.standard.bincode",
            DataItem::HyphenationEnGb => "otisk-text/assets/hyphenation/en-gb.standard.bincode",
            DataItem::HyphenationEnUs => "otisk-text/assets/hyphenation/en-us.standard.bincode",
            DataItem::HyphenationFr => "otisk-text/assets/hyphenation/fr.standard.bincode",
            DataItem::Fogra39 => "otisk-color/assets/icc/CoatedFOGRA39.icc",
        };
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(path);
        std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    }

    #[test]
    fn every_item_describes_its_file() {
        let wrong: Vec<String> = DataItem::ALL
            .into_iter()
            .filter_map(|item| {
                let bytes = source(item);
                item.check(&bytes).err().map(|_| {
                    format!(
                        "{}: {} bytes, {:#018x}",
                        item.name(),
                        bytes.len(),
                        fnv1a(&bytes)
                    )
                })
            })
            .collect();
        assert!(wrong.is_empty(), "the files are:\n{}", wrong.join("\n"));
    }

    #[test]
    fn names_and_bits_are_distinct() {
        let mut bits = 0;
        for item in DataItem::ALL {
            assert_eq!(DataItem::from_name(item.name()), Some(item));
            assert_eq!(bits & item.bit(), 0);
            bits |= item.bit();
        }
    }

    #[test]
    fn a_file_that_is_not_the_item_is_refused() {
        assert_eq!(
            supply("nope.ttf", b""),
            Err(SupplyError::UnknownName("nope.ttf".to_owned()))
        );
        let french = source(DataItem::HyphenationFr);
        let name = DataItem::HyphenationFr.name();
        let truncated = supply(name, &french[..french.len() - 1]);
        assert!(matches!(truncated, Err(SupplyError::WrongLength { .. })));
        let mut damaged = french.clone();
        damaged[100] ^= 1;
        assert_eq!(
            supply(name, &damaged),
            Err(SupplyError::WrongContent { name })
        );
        assert!(SUPPLIED[DataItem::HyphenationFr as usize].get().is_none());
        assert_eq!(supply(name, &french), Ok(()));
        assert_eq!(supply(name, &french), Ok(()));
    }

    #[test]
    fn a_nested_watch_keeps_its_own_record() {
        let ((), outer) = watch(|| {
            record_missing(DataItem::Bold);
            let ((), inner) = watch(|| record_missing(DataItem::Fogra39));
            assert_eq!(inner, [DataItem::Fogra39]);
            record_missing(DataItem::Regular);
        });
        assert_eq!(outer, [DataItem::Regular, DataItem::Bold]);
        assert_eq!(watch(|| ()).1, []);
    }
}
