use crate::ending::Endable;

pub struct Plan {
    pub desktop: bool,
}

pub struct System;

impl System {
    pub fn new() -> Self {
        Self
    }

    pub fn plan(&self, what: &Endable) -> Result<Plan, String> {
        match what {
            Endable::Nothing(why) => Err(why.clone()),
            _ => Err("SebWatch can't end apps on Windows yet.".into()),
        }
    }

    pub fn end(&self, _plan: &Plan) -> Result<(), String> {
        Err("SebWatch can't end apps on Windows yet.".into())
    }

    pub fn kill(&self, plan: &Plan) -> Result<(), String> {
        self.end(plan)
    }

    pub fn alive(&self, _plan: &Plan) -> bool {
        false
    }
}
