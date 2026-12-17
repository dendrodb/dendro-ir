//! Source-encoding / style IR nanopass.
//!
//! `std.encoding_style` is a diagnostic, type-preserving wrapper carrying the
//! byte-exact textual encoding details (whitespace, comments, token spelling)
//! as structured chunks.  It is not semantic SQL and is removed in one
//! nanopass step before optimization/execution via [`strip_encoding_style`].

use crate::model::{Module, OpId, ValueDef, ValueId};
use crate::verify::verify;

pub const ENCODING_STYLE_OP: &str = "std.encoding_style";

/// Find the defining `std.encoding_style` wrapper of `value`, if any.
pub fn encoding_style_op(module: &Module, value: ValueId) -> Option<OpId> {
    let value = module.values.get(value.0 as usize)?;
    let ValueDef::Op { op, .. } = value.def else {
        return None;
    };
    let operation = module.ops.get(op.0 as usize)?;
    (operation.name == ENCODING_STYLE_OP).then_some(op)
}

/// Strip every `std.encoding_style` wrapper reachable from `root`, redirect
/// consumers to the wrapped semantic/structural value, compact the module and
/// verify the result.  Returns the new root (the wrapped value).
pub fn strip_encoding_style(module: &mut Module, mut root: ValueId) -> Result<ValueId, String> {
    loop {
        let Some(op) = encoding_style_op(module, root) else {
            break;
        };
        let input = module.ops[op.0 as usize]
            .operands
            .first()
            .copied()
            .ok_or_else(|| "std.encoding_style missing input operand".to_string())?;
        module.replace_all_uses(root, input);
        module.erase_op(op);
        root = input;
    }
    let new_root = module.compact_live(root);
    verify(module).map_err(|errors| {
        let messages: Vec<String> = errors.into_iter().map(|error| error.message).collect();
        format!("encoding-style strip left invalid IR: {}", messages.join("; "))
    })?;
    Ok(new_root)
}
