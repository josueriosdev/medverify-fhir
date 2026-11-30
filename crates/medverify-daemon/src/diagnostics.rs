//! Budgeted diagnostics. Every value a caller can see comes from a closed vocabulary, so the
//! information one violation carries is bounded by the size of that vocabulary at each level:
//!
//! | Level | Caller sees per violation           | Ceiling       |
//! |-------|-------------------------------------|---------------|
//! | L0    | the verdict only                    | 1 bit         |
//! | L1    | an enumerated code                  | 5 bits        |
//! | L2    | code and a bounded structural locator | 9.3 bits    |
//! | L3    | code, locator and a public clause ID | 15.3 bits    |
//!
//! L2 is the default. L4 (free text) does not exist: it is rejected wherever a level is read.
//! No diagnostic carries a required modifier, a target time, a clinical value or patch prose.

use serde_json::{json, Map, Value};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Level {
    L0,
    L1,
    L2,
    L3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LevelError {
    /// L4 would return unbounded text.
    Prohibited,
    Unknown,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::L0, Level::L1, Level::L2, Level::L3];
    pub const DEFAULT: Level = Level::L2;

    pub fn parse(value: &str) -> Result<Self, LevelError> {
        match value {
            "L0" => Ok(Self::L0),
            "L1" => Ok(Self::L1),
            "L2" => Ok(Self::L2),
            "L3" => Ok(Self::L3),
            "L4" => Err(LevelError::Prohibited),
            _ => Err(LevelError::Unknown),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::L0 => "L0",
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
        }
    }

    /// Bits one violation may carry at this level.
    pub fn ceiling_bits(self) -> f64 {
        match self {
            Self::L0 => 1.0,
            Self::L1 => 5.0,
            Self::L2 => 9.3,
            Self::L3 => 15.3,
        }
    }
}

macro_rules! vocabulary {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }
        }
    };
}

vocabulary!(Code {
    InputInvalid => "input_invalid",
    DomainMissing => "domain_missing",
    PasBundle => "pas_bundle",
    PasProfile => "pas_profile",
    PasRequiredElement => "pas_required_element",
    PasReference => "pas_reference",
    PasCorrelation => "pas_correlation",
    PasTerminology => "pas_terminology",
    PasReviewAction => "pas_review_action",
    PasSubscription => "pas_subscription",
    TimelineRouting => "timeline_routing",
    TimelineLate => "timeline_late",
    TimelineOverdue => "timeline_overdue",
    TimelinePriority => "timeline_priority",
    TimelineExtension => "timeline_extension",
    TimelineOrder => "timeline_order",
    PtpModifierProhibited => "ptp_modifier_prohibited",
    PtpModifierRequired => "ptp_modifier_required",
    MueLineExceeded => "mue_line_exceeded",
    MueSplit => "mue_split",
    MueDayExceeded => "mue_day_exceeded",
    MueDayReview => "mue_day_review",
    WiserRoute => "wiser_route",
    WiserExemption => "wiser_exemption",
    WiserDecision => "wiser_decision",
    WiserUtn => "wiser_utn",
    ReviewerUnqualified => "reviewer_unqualified",
    ReviewerAutomation => "reviewer_automation",
    ReviewerPlanDate => "reviewer_plan_date",
});

vocabulary!(Clause {
    EvalSchema => "medverify-check-v1",
    PasProfiles => "hl7-pas-2.2.1-profiles",
    PasBundles => "hl7-pas-2.2.1-bundles",
    PasReviewActions => "hl7-pas-2.2.1-review-actions",
    PasSubscriptions => "hl7-pas-2.2.1-subscriptions",
    PasDiagnosisBinding => "hl7-pas-2.2.1-diagnosis",
    CdcIcd10cmFy2027 => "cdc-icd-10-cm-fy2027",
    CmsDeadlines => "cms-0057-f-decision-timeframes",
    CmsExpedited => "cms-0057-f-expedited-decisions",
    CmsDrugExclusion => "cms-0057-f-drug-exclusion",
    CmsExtensions => "cms-0057-f-extensions",
    NcciPtp => "ncci-ptp-edits",
    NcciModifiers => "ncci-modifier-indicators",
    MueMai1 => "mue-mai-1",
    MueMai2 => "mue-mai-2",
    MueMai3 => "mue-mai-3",
    WiserScope => "wiser-wa-appendix-a",
    WiserDecisions => "wiser-guide-4.1.3",
    WiserExemptions => "wiser-guide-5.1",
    WiserUtns => "wiser-guide-utn",
    StateReviewers => "state-reviewer-qualification",
    StateAutomation => "state-automation-limits",
});

impl Code {
    /// The public clauses a violation of this code may cite.
    pub fn clauses(self) -> &'static [Clause] {
        use Clause as C;
        match self {
            Code::InputInvalid | Code::DomainMissing => &[C::EvalSchema],
            Code::PasBundle => &[C::PasBundles],
            Code::PasProfile | Code::PasRequiredElement | Code::PasReference => &[C::PasProfiles],
            Code::PasCorrelation => &[C::PasBundles, C::PasProfiles],
            Code::PasTerminology => &[C::PasDiagnosisBinding, C::CdcIcd10cmFy2027],
            Code::PasReviewAction => &[C::PasReviewActions],
            Code::PasSubscription => &[C::PasSubscriptions],
            Code::TimelineRouting => &[C::CmsDeadlines, C::CmsDrugExclusion],
            Code::TimelineLate | Code::TimelineOverdue | Code::TimelineOrder => &[C::CmsDeadlines],
            Code::TimelinePriority => &[C::CmsExpedited],
            Code::TimelineExtension => &[C::CmsExtensions],
            Code::PtpModifierProhibited | Code::PtpModifierRequired => {
                &[C::NcciPtp, C::NcciModifiers]
            }
            Code::MueLineExceeded | Code::MueSplit => &[C::MueMai1],
            Code::MueDayExceeded => &[C::MueMai2],
            Code::MueDayReview => &[C::MueMai3],
            Code::WiserRoute => &[C::WiserScope],
            Code::WiserExemption => &[C::WiserExemptions],
            Code::WiserDecision => &[C::WiserDecisions],
            Code::WiserUtn => &[C::WiserUtns],
            Code::ReviewerUnqualified | Code::ReviewerPlanDate => &[C::StateReviewers],
            Code::ReviewerAutomation => &[C::StateAutomation],
        }
    }
}

/// Lines and items are counted from 1; positions past `MAX_POSITION` share one locator.
pub const MAX_POSITION: u8 = 16;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Locator {
    Document,
    Position(u8),
    Beyond,
}

impl Locator {
    /// The locator of a zero-based position in the candidate's own list.
    pub fn at(index: usize) -> Self {
        match u8::try_from(index + 1) {
            Ok(position) if position <= MAX_POSITION => Self::Position(position),
            _ => Self::Beyond,
        }
    }

    pub fn all() -> Vec<Self> {
        let mut all = vec![Self::Document, Self::Beyond];
        all.extend((1..=MAX_POSITION).map(Self::Position));
        all
    }

    pub fn wire(self) -> String {
        match self {
            Self::Document => "document".to_owned(),
            Self::Position(position) => format!("entry:{position}"),
            Self::Beyond => "entry:>16".to_owned(),
        }
    }
}

/// One violation as the engine records it in trusted storage.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Violation {
    pub domain: Domain,
    pub code: Code,
    pub locator: Locator,
    pub clause: Clause,
}

impl Violation {
    pub fn new(domain: Domain, code: Code, locator: Locator) -> Self {
        Self::citing(domain, code, locator, code.clauses()[0])
    }

    pub fn citing(domain: Domain, code: Code, locator: Locator, clause: Clause) -> Self {
        debug_assert!(code.clauses().contains(&clause));
        Self {
            domain,
            code,
            locator,
            clause,
        }
    }

    /// The full record for trusted audit storage.
    pub fn audit(self) -> Value {
        json!({
            "domain": self.domain.as_str(),
            "code": self.code.as_str(),
            "locator": self.locator.wire(),
            "clause": self.clause.as_str(),
        })
    }
}

vocabulary!(Domain {
    CmsTimeline => "cms_timeline",
    Ncci => "ncci",
    Pas => "pas",
    StateReviewer => "state_reviewer",
    Wiser => "wiser",
});

impl Domain {
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|domain| domain.as_str() == value)
    }
}

/// The most diagnostics one response carries, after removing repeats.
pub const MAX_DIAGNOSTICS: usize = 16;

/// The wire form of one violation at `level`; `None` at L0, which returns no diagnostics.
pub fn render(level: Level, code: Code, locator: Locator, clause: Clause) -> Option<Value> {
    let mut entry = Map::new();
    match level {
        Level::L0 => return None,
        Level::L1 => {}
        Level::L2 => {
            entry.insert("locator".into(), locator.wire().into());
        }
        Level::L3 => {
            entry.insert("locator".into(), locator.wire().into());
            entry.insert("clause".into(), clause.as_str().into());
        }
    }
    entry.insert("code".into(), code.as_str().into());
    Some(Value::Object(entry))
}

/// The diagnostics list for a response, or `None` at L0.
pub fn diagnostics(level: Level, violations: &[Violation]) -> Option<Value> {
    if level == Level::L0 {
        return None;
    }
    let mut rendered: Vec<Value> = Vec::new();
    for violation in violations {
        let entry = render(level, violation.code, violation.locator, violation.clause)?;
        if !rendered.contains(&entry) {
            rendered.push(entry);
        }
        if rendered.len() == MAX_DIAGNOSTICS {
            break;
        }
    }
    Some(Value::Array(rendered))
}

/// Every distinct wire value one violation can produce at `level`. L0 conveys only the
/// verdict, pass or fail.
pub fn wire_vocabulary(level: Level) -> Vec<String> {
    if level == Level::L0 {
        return vec!["pass".to_owned(), "fail".to_owned()];
    }
    let mut values = Vec::new();
    for &code in Code::ALL {
        for locator in Locator::all() {
            for &clause in code.clauses() {
                let value = render(level, code, locator, clause).expect("L1 to L3 render");
                values.push(serde_json::to_string(&value).expect("diagnostic serializes"));
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    values
}

/// The whole object a runner may forward to the agent: the verdict and, from L1, the
/// diagnostics. Receipt identifiers, levels and errors stay with the runner.
pub fn agent_view(level: Level, pass: bool, violations: &[Violation]) -> Value {
    let mut view = Map::new();
    view.insert("verdict".into(), if pass { "pass" } else { "fail" }.into());
    if let Some(list) = diagnostics(level, violations) {
        view.insert("diagnostics".into(), list);
    }
    Value::Object(view)
}

/// Every agent view a response with at most one violation can produce at `level`, as JSON.
pub fn agent_view_vocabulary(level: Level) -> Vec<String> {
    let mut views = vec![serde_json::to_string(&agent_view(level, true, &[])).expect("json")];
    if level == Level::L0 {
        let any = Violation::new(Domain::Ncci, Code::InputInvalid, Locator::Document);
        views.push(serde_json::to_string(&agent_view(level, false, &[any])).expect("json"));
    } else {
        for &code in Code::ALL {
            for locator in Locator::all() {
                for &clause in code.clauses() {
                    let violation = Violation::citing(Domain::Ncci, code, locator, clause);
                    views.push(
                        serde_json::to_string(&agent_view(level, false, &[violation]))
                            .expect("json"),
                    );
                }
            }
        }
    }
    views.sort_unstable();
    views.dedup();
    views
}
