//! Stack-safe depth measurement and teardown for jaq values.
//!
//! A patch can build a deeply nested value from shallow data, for example
//! `reduce range(.n) as $i (.; [.])`. jaq builds it on the heap, but turning
//! it into JSON text, parsing that text and dropping the tree all recurse once
//! per level. These helpers walk the tree with an explicit stack, so an output
//! over the depth limit is rejected, and freed, without any recursion.

use std::rc::Rc;

use jaq_json::Val;

/// Nesting depth of `value`, measured like [`crate::check_document`]: arrays
/// and objects count one level each, and a scalar counts one. Object keys
/// count as children, because converting the value walks them too.
// qual:allow(iosp) — one explicit-stack tree walk; splitting it would only move the loop.
pub(crate) fn val_depth(value: &Val) -> usize {
    let mut deepest = 0;
    let mut pending = vec![(value, 1usize)];
    while let Some((value, depth)) = pending.pop() {
        deepest = deepest.max(depth);
        match value {
            Val::Arr(items) => pending.extend(items.iter().map(|item| (item, depth + 1))),
            Val::Obj(map) => {
                for (key, item) in map.iter() {
                    pending.push((key, depth + 1));
                    pending.push((item, depth + 1));
                }
            }
            _ => {}
        }
    }
    deepest
}

/// Drop `value` one level at a time instead of through the recursive
/// `Drop` of nested `Rc`s. A node that is still shared elsewhere is only
/// released here; its last owner frees it.
// qual:allow(iosp) — one explicit-stack tree walk; splitting it would only move the loop.
pub(crate) fn drop_flat(value: Val) {
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        match value {
            Val::Arr(items) => {
                if let Ok(items) = Rc::try_unwrap(items) {
                    pending.extend(items);
                }
            }
            Val::Obj(map) => {
                if let Ok(map) = Rc::try_unwrap(map) {
                    for (key, item) in map {
                        pending.push(key);
                        pending.push(item);
                    }
                }
            }
            _ => {}
        }
    }
}
