use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use clippy_utils::diagnostics::span_lint_and_then;
use clippy_utils::macros::macro_backtrace;
use clippy_utils::res::MaybeResPath;
use clippy_utils::ty::{implements_trait, option_arg_ty};
use clippy_utils::{is_lint_allowed, peel_blocks, sym};
use rustc_hir::def::{DefKind, Res};
use rustc_hir::def_id::DefId;
use rustc_hir::{Expr, ExprKind, MatchSource, PatKind, StructTailExpr};
use rustc_lint::{EarlyContext, EarlyLintPass, LateContext, LateLintPass};
use rustc_middle::ty::{self, Ty};
use rustc_span::BytePos;

rustc_session::declare_lint! {
    /// A Result is mapped to a single unambiguous thiserror source and immediately propagated.
    pub MANUAL_THISERROR_FROM,
    Allow,
    "use thiserror's #[from] and ? for a direct error conversion"
}

#[derive(Clone, Copy)]
enum Source {
    Explicit,
    Derived,
}

// rustc drops derive helper attributes before type checking. Keep their
// source positions until the late pass can resolve the exact variant.
#[derive(Clone, Default)]
pub struct ManualThiserrorFrom(Arc<Mutex<HashMap<BytePos, Source>>>);

rustc_session::impl_lint_pass!(ManualThiserrorFrom => [MANUAL_THISERROR_FROM]);

impl EarlyLintPass for ManualThiserrorFrom {
    fn check_item(&mut self, _: &EarlyContext<'_>, item: &rustc_ast::Item) {
        if let rustc_ast::ItemKind::Struct(_, _, data) = &item.kind {
            self.record(data);
        }
    }

    fn check_variant(&mut self, _: &EarlyContext<'_>, variant: &rustc_ast::Variant) {
        self.record(&variant.data);
    }
}

impl ManualThiserrorFrom {
    fn record(&self, data: &rustc_ast::VariantData) {
        let [field] = data.fields() else { return };
        if field.span.from_expansion() {
            return;
        }
        let attr = |name: &str| field.attrs.iter().any(|a| a.name().is_some_and(|n| n.as_str() == name));
        let source = if attr("from") {
            Source::Derived
        } else if attr("source") || field.ident.is_some_and(|i| i.name.as_str() == "source") {
            Source::Explicit
        } else {
            return;
        };
        if let Ok(mut fields) = self.0.lock() {
            fields.insert(field.span.lo(), source);
        }
    }
}

impl<'tcx> LateLintPass<'tcx> for ManualThiserrorFrom {
    fn check_expr(&mut self, cx: &LateContext<'tcx>, expr: &'tcx Expr<'tcx>) {
        let ExprKind::Match(branch, arms, MatchSource::TryDesugar(_)) = expr.kind else {
            return;
        };
        let ExprKind::Call(_, [mapped]) = branch.kind else {
            return;
        };
        let ExprKind::MethodCall(method, receiver, [mapper], span) = mapped.kind else {
            return;
        };
        if method.ident.name != sym::map_err
            || mapped.span.from_expansion()
            || is_lint_allowed(cx, MANUAL_THISERROR_FROM, mapped.hir_id)
        {
            return;
        }

        // The residual return in the desugared '?' gives the actual destination,
        // including inside async functions and closures.
        let Some(ret) = arms.iter().find_map(|arm| match arm.body.kind {
            ExprKind::Ret(Some(value)) => Some(value),
            _ => None,
        }) else {
            return;
        };
        let types = cx.typeck_results();
        let Some(source) = result_error(cx, types.expr_ty(receiver)) else {
            return;
        };
        let Some(target) = result_error(cx, types.expr_ty(mapped)) else {
            return;
        };
        if result_error(cx, types.expr_ty(ret)) != Some(target) {
            return;
        }
        let Some(variant) = wrapper(cx, mapper) else { return };
        let Some(field) = unique_source(cx, target, variant, source) else {
            return;
        };
        let Some(kind) = self
            .0
            .lock()
            .ok()
            .and_then(|fields| fields.get(&cx.tcx.def_span(field).lo()).copied())
        else {
            return;
        };
        let derived = matches!(kind, Source::Derived);
        let Some(from) = cx.tcx.get_diagnostic_item(sym::From) else {
            return;
        };
        if derived != implements_trait(cx, target, from, &[source.into()]) {
            return;
        }

        span_lint_and_then(
            cx,
            MANUAL_THISERROR_FROM,
            span,
            "this error mapping only wraps the source before `?`",
            |diag| {
                if !derived {
                    diag.span_help(
                        cx.tcx.def_span(field),
                        "use `#[from]` here to derive the conversion and preserve the source",
                    );
                }
                diag.help("remove `.map_err(...)` and propagate the original result with `?`");
            },
        );
    }
}

fn result_error<'tcx>(cx: &LateContext<'tcx>, ty: Ty<'tcx>) -> Option<Ty<'tcx>> {
    if let ty::Adt(def, args) = ty.kind()
        && cx.tcx.is_diagnostic_item(sym::Result, def.did())
    {
        return Some(args.type_at(1));
    }
    None
}

fn wrapper(cx: &LateContext<'_>, mapper: &Expr<'_>) -> Option<DefId> {
    let constructor = match mapper.kind {
        ExprKind::Closure(closure) => {
            let body = cx.tcx.hir_body(closure.body);
            let [param] = body.params else { return None };
            let PatKind::Binding(_, binding, _, None) = param.pat.kind else {
                return None;
            };
            let value = peel_blocks(body.value);
            if value.span.from_expansion() {
                return None;
            }
            match value.kind {
                ExprKind::Struct(path, [field], StructTailExpr::None) if field.expr.res_local_id() == Some(binding) => {
                    return cx.qpath_res(path, value.hir_id).opt_def_id();
                }
                ExprKind::Call(fun, [arg]) if arg.res_local_id() == Some(binding) => fun,
                _ => return None,
            }
        }
        _ => mapper,
    };
    let ExprKind::Path(ref path) = constructor.kind else {
        return None;
    };
    let Res::Def(DefKind::Ctor(..), id) = cx.qpath_res(path, constructor.hir_id) else {
        return None;
    };
    Some(cx.tcx.parent(id))
}

fn unique_source<'tcx>(cx: &LateContext<'tcx>, target: Ty<'tcx>, variant: DefId, source: Ty<'tcx>) -> Option<DefId> {
    let ty::Adt(def, args) = target.kind() else { return None };
    if !def.did().is_local() || !args.is_empty() || source == target {
        return None;
    }
    let variant = def.variants().iter().find(|v| v.def_id == variant)?;
    let [field] = variant.fields.raw.as_slice() else {
        return None;
    };
    // On Option<E>, thiserror derives From<E>, not From<Option<E>>.
    if field.ty(cx.tcx, args) != source
        || option_arg_ty(cx, source).is_some()
        || def.all_fields().any(|other| {
            let ty = other.ty(cx.tcx, args);
            other.did != field.did && (ty == source || option_arg_ty(cx, ty) == Some(source))
        })
    {
        return None;
    }

    let error = cx.tcx.get_diagnostic_item(sym::Error)?;
    cx.tcx
        .non_blanket_impls_for_ty(error, target)
        .any(|id| {
            macro_backtrace(cx.tcx.def_span(id))
                .any(|call| cx.tcx.crate_name(call.def_id.krate).as_str() == "thiserror_impl")
        })
        .then_some(field.did)
}
