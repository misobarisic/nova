//! The Java sources shared with Nova Reader are rendered from nova-android's
//! templates. The committed copies are what cargo-apk2 compiles, so they must
//! stay equal to the rendering. Set `NOVA_UPDATE_JAVA=1` to rewrite them after changing the names.
use nova_android::java::Names;
use std::path::Path;

const NAMES: Names = Names {
    package: "dev.misob.nova",
    prefix: "Nova",
    channel_id: "nova.background",
    wake_lock_tag: "nova:downloads",
};

#[test]
fn background_service_matches_the_shared_template() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("android/java/dev/misob/nova")
        .join(NAMES.background_service_file());
    let rendered = NAMES.background_service();
    if std::env::var_os("NOVA_UPDATE_JAVA").is_some() {
        std::fs::write(&path, &rendered).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap();
    assert!(
        committed == rendered,
        "{} differs from the shared template; run with NOVA_UPDATE_JAVA=1",
        path.display()
    );
}

/// The library the rendered classes with `native` methods load.
const LIBRARY: &str = "nova";

#[test]
fn qr_scanner_matches_the_shared_template() {
    matches_rendering(NAMES.qr_scanner_file(), NAMES.qr_scanner(LIBRARY));
}

#[test]
fn sync_job_matches_the_shared_template() {
    matches_rendering(NAMES.sync_job_file(), NAMES.sync_job(LIBRARY));
}

#[test]
fn document_classes_match_the_shared_templates() {
    matches_rendering(NAMES.documents_file(), NAMES.documents());
    matches_rendering(NAMES.document_picker_file(), NAMES.document_picker());
    matches_rendering(NAMES.open_activity_file(), NAMES.open_activity());
}

/// A missing native function only fails on a device, at the first call.
#[test]
fn rust_exports_what_the_rendered_classes_call() {
    let rust = [
        include_str!("../src/app/android_qr.rs"),
        include_str!("../src/app/android_bg.rs"),
    ]
    .concat();
    for source in [NAMES.qr_scanner(LIBRARY), NAMES.sync_job(LIBRARY)] {
        let symbols = nova_android::java::native_symbols(&source);
        assert!(!symbols.is_empty());
        for symbol in symbols {
            assert!(rust.contains(&format!("fn {symbol}(")), "{symbol}");
        }
    }
}

/// The in-app updater's bridge and provider come from nova-update's templates
/// (rendered by nova-android) too.
fn matches_rendering(file: String, rendered: String) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("android/java/dev/misob/nova")
        .join(file);
    if std::env::var_os("NOVA_UPDATE_JAVA").is_some() {
        std::fs::write(&path, &rendered).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap();
    assert!(
        committed == rendered,
        "{} differs from the shared template; run with NOVA_UPDATE_JAVA=1",
        path.display()
    );
}

#[test]
fn update_installer_matches_the_shared_template() {
    matches_rendering(NAMES.update_installer_file(), NAMES.update_installer());
}

#[test]
fn update_provider_matches_the_shared_template() {
    matches_rendering(NAMES.update_provider_file(), NAMES.update_provider());
}
