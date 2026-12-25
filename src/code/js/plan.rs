//! The host bridge of `plan.rename` and `plan.delete`.

use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::{Ctx, Exception, Function, Object, Value};

use super::{RunState, to_js};
use crate::code::model::{LookupKey, PlanData};
use crate::query::SymbolChange;

/// The most plans that one program can ask for. The server makes two plans at a
/// time and one plan of a large repository takes 1 to 2 s, so 16 plans take up
/// to 16 s of the 25 s that a call has by default.
const MAX_PROGRAM_PLANS: usize = 16;

pub(super) fn install_plan_bridge<'js>(
    ctx: &Ctx<'js>,
    host: &Object<'js>,
    state: &Rc<RefCell<RunState>>,
) -> rquickjs::Result<()> {
    let st = Rc::clone(state);
    host.set(
        "plan",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, raw: String| -> rquickjs::Result<Value<'js>> {
                let change: SymbolChange = serde_json::from_str(&raw)
                    .map_err(|error| Exception::throw_type(&ctx, &format!("plan: {error}")))?;
                let mut state = st.borrow_mut();
                if let Some(plan) = state.cache.plans.get(&change) {
                    return to_js(&ctx, plan);
                }
                state.missing.insert(LookupKey::Plan(change));
                let is_plan = |key: &LookupKey| matches!(key, LookupKey::Plan(_));
                let asked = state.missing.iter().filter(|key| is_plan(key)).count();
                if state.cache.plans.len() + asked > MAX_PROGRAM_PLANS {
                    // The program fails, so the server must not make its plans.
                    state.missing.retain(|key| !is_plan(key));
                    return Err(Exception::throw_range(
                        &ctx,
                        &format!(
                            "one program can ask for {MAX_PROGRAM_PLANS} plans, because one plan \
                             of a large repository takes 1 to 2 s. Narrow the targets first, for \
                             example with .first({MAX_PROGRAM_PLANS})."
                        ),
                    ));
                }
                to_js(&ctx, &PlanData::default())
            },
        )?,
    )
}
