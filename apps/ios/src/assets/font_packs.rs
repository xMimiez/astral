use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::sel;
use objc2_core_foundation::CGFloat;
use objc2_foundation::{NSString, NSURL};

use crate::runtime::bridging::text;
use crate::runtime::swizzle::{Kind, replace};

const PROCESS_SCOPE: u32 = 1;
const DISCORD_FONT_PREFIX: &str = "ggsans-";
const NAME_FONT_LIMIT: u64 = 512 * 1024;
// Discord asset hashes; downloading them at runtime keeps proprietary fonts out of the repository.
const NAME_FONT_ASSETS: [&str; 12] = [
    "33d4f12a85e1f736",
    "e6f5f44abb520735",
    "c560709c3470bb66",
    "52b541f86401a5b6",
    "69c735ca5c604de7",
    "8f20cb550d739cea",
    "27b34a77ba5d693e",
    "45ef50dce38a931a",
    "4841dace333e9054",
    "c00df4f25667809b",
    "aa59ae54ce7e540a",
    "a7bafac436428e6c",
];

static NAME_FONTS_STARTED: AtomicBool = AtomicBool::new(false);

type FontWithNameSize =
    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSString, CGFloat) -> *mut AnyObject;

static ORIGINAL: OnceLock<FontWithNameSize> = OnceLock::new();
static REGISTERED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontManagerRegisterFontsForURL(
        url: *const NSURL,
        scope: u32,
        error: *mut *mut AnyObject,
    ) -> bool;
}

fn register_once(file: &str) {
    let fresh = REGISTERED
        .lock()
        .map(|mut registered| {
            registered
                .get_or_insert_with(HashSet::new)
                .insert(file.to_owned())
        })
        .unwrap_or(false);

    if fresh {
        let url = NSURL::fileURLWithPath(&NSString::from_str(file));

        unsafe {
            CTFontManagerRegisterFontsForURL(&raw const *url, PROCESS_SCOPE, core::ptr::null_mut())
        };
    }
}

fn valid_name_font(file: &str) -> bool {
    std::fs::read(file)
        .map(|bytes| {
            bytes.starts_with(&[0, 1, 0, 0])
                || bytes.starts_with(b"true")
                || bytes.starts_with(b"OTTO")
        })
        .unwrap_or(false)
}

fn download_name_fonts() {
    let directory = crate::launch::bootstrap::state_directory().to_owned();

    if directory.is_empty() {
        return;
    }

    let root = format!("{directory}/display-name-fonts");

    if std::fs::create_dir_all(&root).is_err() {
        return;
    }

    for asset in NAME_FONT_ASSETS {
        let file = format!("{root}/{asset}.ttf");

        if valid_name_font(&file) {
            register_once(&file);
            continue;
        }

        let url = format!("https://discord.com/assets/{asset}.woff2");
        let Some(bytes) = astral_core::network::http::fetch_https(&url, NAME_FONT_LIMIT) else {
            continue;
        };

        if !bytes.starts_with(b"wOF2") {
            continue;
        }

        let Ok(bytes) = wuff::decompress_woff2(&bytes) else {
            continue;
        };
        let temporary = format!("{file}.download");

        if std::fs::write(&temporary, bytes).is_ok() && std::fs::rename(&temporary, &file).is_ok() {
            register_once(&file);
        } else {
            let _ = std::fs::remove_file(temporary);
        }
    }
}

fn install_name_fonts() {
    if NAME_FONTS_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }

    let _ = std::thread::Builder::new()
        .name("astral-name-fonts".to_owned())
        .spawn(download_name_fonts);
}

fn replacement_name(name: &str) -> Option<String> {
    if !name.starts_with(DISCORD_FONT_PREFIX) {
        return None;
    }

    let found = astral_core::app::fonts::replacement(name)?;

    if found.face.name.is_empty() {
        return None;
    }

    if !found.face.file.is_empty() {
        register_once(&found.face.file);
    }

    Some(found.face.name)
}

unsafe extern "C-unwind" fn font_with_name_size(
    font_class: *mut AnyObject,
    selector: Sel,
    name: *mut NSString,
    size: CGFloat,
) -> *mut AnyObject {
    let Some(original) = ORIGINAL.get() else {
        return core::ptr::null_mut();
    };

    let replacement = unsafe { name.as_ref() }.and_then(|name| replacement_name(&text(name)));

    if let Some(replacement) = replacement {
        let replaced = NSString::from_str(&replacement);

        let font = unsafe {
            original(
                font_class,
                selector,
                objc2::rc::Retained::as_ptr(&replaced).cast_mut(),
                size,
            )
        };

        if !font.is_null() {
            return font;
        }
    }

    unsafe { original(font_class, selector, name, size) }
}

#[unsafe(no_mangle)]
pub extern "C" fn AstralInstallFontPacks() {
    install_name_fonts();

    let Some(font) = AnyClass::get(c"UIFont") else {
        return;
    };

    if ORIGINAL.get().is_some() {
        return;
    }

    let replacement = unsafe { core::mem::transmute::<FontWithNameSize, Imp>(font_with_name_size) };

    if let Some(original) =
        unsafe { replace(font, &Kind::Class, sel!(fontWithName:size:), replacement) }
    {
        let _ = ORIGINAL.set(unsafe { core::mem::transmute::<Imp, FontWithNameSize>(original) });
    }
}
