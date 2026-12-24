//! Thin compatibility re-exports delegating AOT runtime hooks to `eronom_core::aot_rt` and `eronom_core::gc`.

pub use eronom_core::aot_rt::{
    er_aot_cleanup as er_runtime_cleanup,
    er_aot_gc_collect,
    er_aot_gc_safepoint,
    er_aot_get_global,
    er_aot_has_exc,
    er_aot_init as er_runtime_init,
    er_aot_intern_str,
    er_aot_is_truthy,
    er_aot_json_parse,
    er_aot_json_stringify,
    er_aot_pop_roots,
    er_aot_print_newline,
    er_aot_print_val,
    er_aot_println_val,
    er_aot_push_roots,
    er_aot_set_global,
    er_aot_str_concat,
    er_aot_take_exc,
    er_aot_throw,
    er_aot_val_add,
    er_aot_val_bitop,
    er_aot_val_cmp,
    er_aot_val_div,
    er_aot_val_eq,
    er_aot_val_mod,
    er_aot_val_mul,
    er_aot_val_sub,
    resolve_aot_symbol,
};

pub fn resolve_symbol(name: &str) -> Option<*const ()> {
    resolve_aot_symbol(name)
}
