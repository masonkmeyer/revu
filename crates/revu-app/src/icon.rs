//! Set a Dock icon even when launched as a standalone `revu` executable.

#[cfg(target_os = "macos")]
pub fn install() {
    use cocoa::{
        appkit::{NSApp, NSApplication, NSImage},
        base::nil,
        foundation::{NSAutoreleasePool, NSData},
    };
    let bytes = include_bytes!("../assets/revu.png");
    // GPUI invokes this on the main thread after creating NSApplication.
    unsafe {
        let data = NSData::dataWithBytes_length_(nil, bytes.as_ptr().cast(), bytes.len() as _);
        let image = NSImage::initWithData_(NSImage::alloc(nil), data);
        if image != nil {
            NSApp().setApplicationIconImage_(image);
            image.autorelease();
        } else {
            eprintln!("revu: couldn't decode the application icon");
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install() {}
