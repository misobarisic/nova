//! Windows: a start as the update's swap helper (`nova.exe --apply-update …`).
//! nova-update's `swap` does the unpacked bundle's file swap and rollback;
//! this only supplies Nova's product description.
pub fn helper_main() -> Option<i32> {
    nova_update::swap::helper_main(&crate::app::update_product())
}
