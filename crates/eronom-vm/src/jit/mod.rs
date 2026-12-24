pub mod background;
pub mod feedback;
pub mod helpers;
pub mod loop_opt;
pub mod profile;
pub mod clif;

// Re-export key JIT interface functions
pub use clif::{
    clif_compile_function as compile_function,
    clif_reset_jit_state as reset_jit_state,
};

pub fn init_jit_hooks() {
    crate::vm::execute::types::set_jit_hooks(
        clif::clif_compile_function,
        clif::clif_reset_jit_state,
        helpers::reset_global_ic,
    );
}

