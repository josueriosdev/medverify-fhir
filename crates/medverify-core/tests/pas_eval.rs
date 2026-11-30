//! Evaluation-mode PAS checks: strict profile declarations and ICD-10-CM membership.

use medverify_core::fhir_pas::*;
use medverify_core::icd10::{self, Expected, Icd10Set};
use serde_json::{json, Value};
use std::io::Cursor;

const PAS: &str = "http://hl7.org/fhir/us/davinci-pas/StructureDefinition/";
const BACKPORT: &str = "http://hl7.org/fhir/uv/subscriptions-backport/StructureDefinition/";
const TOPIC: &str = "http://hl7.org/fhir/us/davinci-pas/SubscriptionTopic/PASSubscriptionTopic";
const ICD10: &str = "http://hl7.org/fhir/sid/icd-10-cm";

struct Codes {
    _directory: tempfile::TempDir,
    set: Icd10Set,
}

fn codes() -> Codes {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("icd10.bin");
    let source = b"G40919  Epilepsy, unspecified, intractable\nN3941   Urge incontinence\nM5416   Radiculopathy, lumbar region\n";
    let records = icd10::read_source(Cursor::new(&source[..])).unwrap();
    icd10::write_set(std::fs::File::create(&path).unwrap(), "FY2027", &records).unwrap();
    let expected = Expected {
        release: "FY2027",
        count: 3,
        payload_sha256: None,
    };
    Codes {
        set: Icd10Set::open(&path, &expected).unwrap(),
        _directory: directory,
    }
}

impl Codes {
    fn eval(&self) -> EvalContext<'_> {
        EvalContext { icd10cm: &self.set }
    }
}

fn request() -> Value {
    let mut value = parse_json(include_str!("fixtures/pas/request.json")).unwrap();
    value["entry"][0]["resource"]["diagnosis"] = json!([{
        "sequence": 1,
        "diagnosisCodeableConcept": {"coding": [{"system": ICD10, "code": "M54.16"}]}
    }]);
    value
}

fn response() -> Value {
    parse_json(include_str!("fixtures/pas/response.json")).unwrap()
}

fn diagnosis(value: &mut Value) -> &mut Value {
    &mut value["entry"][0]["resource"]["diagnosis"][0]["diagnosisCodeableConcept"]
}

fn entry_index(value: &Value, url_suffix: &str) -> usize {
    value["entry"]
        .as_array()
        .unwrap()
        .iter()
        .position(|entry| entry["fullUrl"].as_str().unwrap().ends_with(url_suffix))
        .unwrap()
}

#[test]
fn eval_accepts_the_fixture_and_both_icd10_spellings() {
    let codes = codes();
    let mut value = request();
    assert!(validate_request_eval(&value, codes.eval()).is_ok());
    *diagnosis(&mut value) = json!({"coding": [{"system": ICD10, "code": "M5416"}]});
    assert!(validate_request_eval(&value, codes.eval()).is_ok());
    // A further coding from another system is allowed beside the ICD-10-CM coding.
    *diagnosis(&mut value) = json!({"coding": [
        {"system": "http://snomed.info/sct", "code": "128196005"},
        {"system": ICD10, "code": "M54.16"}
    ]});
    assert!(validate_request_eval(&value, codes.eval()).is_ok());
}

#[test]
fn eval_requires_a_pas_profile_on_every_checked_resource() {
    let codes = codes();
    let base = request();
    // The ordinary validator accepts an omitted declaration.
    let mut omitted = base.clone();
    omitted["entry"][0]["resource"]
        .as_object_mut()
        .unwrap()
        .remove("meta");
    assert!(validate_request(&omitted).is_ok());
    assert_eq!(
        validate_request_eval(&omitted, codes.eval()).err(),
        Some(Error::Profile("profile-claim"))
    );

    let mut bundle = base.clone();
    bundle.as_object_mut().unwrap().remove("meta");
    assert!(validate_request(&bundle).is_ok());
    assert!(validate_request_eval(&bundle, codes.eval()).is_err());

    for (suffix, name) in [
        ("Patient/patient", "profile-beneficiary"),
        ("Organization/payer", "profile-insurer"),
        ("Organization/provider", "profile-requestor"),
        ("Coverage/coverage", "profile-coverage"),
    ] {
        let mut value = base.clone();
        let index = entry_index(&value, suffix);
        value["entry"][index]["resource"]
            .as_object_mut()
            .unwrap()
            .remove("meta");
        assert!(validate_request(&value).is_ok(), "{suffix}");
        assert_eq!(
            validate_request_eval(&value, codes.eval()).err(),
            Some(Error::Profile(name)),
            "{suffix}"
        );
        // A declaration that names only an unrelated profile is not enough either.
        value["entry"][index]["resource"]["meta"] =
            json!({"profile": ["http://hl7.org/fhir/us/core/StructureDefinition/us-core-patient"]});
        assert!(validate_request(&value).is_ok(), "{suffix}");
        assert!(
            validate_request_eval(&value, codes.eval()).is_err(),
            "{suffix}"
        );
    }
}

#[test]
fn eval_validates_every_icd10_coding_and_rejects_wrong_systems() {
    let codes = codes();
    let cases = [
        (
            json!({"coding": [{"system": "http://snomed.info/sct", "code": "128196005"}]}),
            "ICD-10-CM required",
        ),
        (
            json!({"coding": [{"system": "http://hl7.org/fhir/sid/icd-10", "code": "M54.16"}]}),
            "ICD-10-CM required",
        ),
        (
            json!({"coding": [{"system": "http://hl7.org/fhir/sid/icd-10-cm|2027", "code": "M54.16"}]}),
            "ICD-10-CM system",
        ),
        (
            json!({"coding": [{"system": "http://hl7.org/fhir/sid/ICD-10-CM", "code": "M54.16"}]}),
            "ICD-10-CM system",
        ),
        (
            json!({"coding": [{"system": ICD10, "code": "m54.16"}]}),
            "ICD-10-CM malformed",
        ),
        (
            json!({"coding": [{"system": ICD10, "code": "M5.416"}]}),
            "ICD-10-CM malformed",
        ),
        (
            json!({"coding": [{"system": ICD10, "code": "M54."}]}),
            "ICD-10-CM malformed",
        ),
        (
            json!({"coding": [{"system": ICD10, "code": "M54.17"}]}),
            "ICD-10-CM unknown",
        ),
        (
            json!({"coding": [{"system": ICD10, "code": "M54"}]}),
            "ICD-10-CM unknown",
        ),
        // Every coding claiming the system is checked, not only the first.
        (
            json!({"coding": [
                {"system": ICD10, "code": "M54.16"},
                {"system": ICD10, "code": "Z99.99"}
            ]}),
            "ICD-10-CM unknown",
        ),
        (
            json!({"coding": [
                {"system": ICD10, "code": "M54.16"},
                {"system": "urn:oid:2.16.840.1.113883.6.90", "code": "Z9999"}
            ]}),
            "ICD-10-CM unknown",
        ),
        // The OID spelling is checked but does not stand in for the canonical URI.
        (
            json!({"coding": [{"system": "urn:oid:2.16.840.1.113883.6.90", "code": "M5416"}]}),
            "ICD-10-CM required",
        ),
    ];
    for (concept, expected) in cases {
        let mut value = request();
        *diagnosis(&mut value) = concept.clone();
        assert!(validate_request(&value).is_ok(), "{concept}");
        assert_eq!(
            validate_request_eval(&value, codes.eval()).err(),
            Some(Error::Terminology(expected)),
            "{concept}"
        );
    }
    // Text alone fails in both modes.
    let mut value = request();
    *diagnosis(&mut value) = json!({"text": "lumbar radiculopathy"});
    assert!(validate_request(&value).is_err());
    assert!(validate_request_eval(&value, codes.eval()).is_err());
}

#[test]
fn eval_checks_the_claim_carried_in_an_update() {
    let codes = codes();
    let mut value = request();
    let mut previous = value["entry"][0].clone();
    previous["fullUrl"] = json!("https://example.test/fhir/Claim/previous");
    previous["resource"]["id"] = json!("previous");
    value["entry"][0]["resource"]["meta"]["profile"][0] =
        json!(format!("{PAS}profile-claim-update"));
    value["entry"][0]["resource"]["related"] = json!([{
        "claim": {"reference": "Claim/previous"},
        "relationship": {"coding": [{"system": "http://terminology.hl7.org/CodeSystem/ex-relatedclaimrelationship", "code": "prior"}]}
    }]);
    value["entry"].as_array_mut().unwrap().push(previous);
    let last = value["entry"].as_array().unwrap().len() - 1;
    assert!(validate_request_eval(&value, codes.eval()).is_ok());

    let mut unknown = value.clone();
    unknown["entry"][last]["resource"]["diagnosis"][0]["diagnosisCodeableConcept"]["coding"][0]
        ["code"] = json!("Q99.99");
    assert!(validate_request(&unknown).is_ok());
    assert_eq!(
        validate_request_eval(&unknown, codes.eval()).err(),
        Some(Error::Terminology("ICD-10-CM unknown"))
    );

    let mut uncoded = value.clone();
    uncoded["entry"][last]["resource"]["item"][0]["category"] = json!({"text": "surgical"});
    assert!(validate_request(&uncoded).is_ok());
    assert_eq!(
        validate_request_eval(&uncoded, codes.eval()).err(),
        Some(Error::Profile("Claim.item"))
    );

    let mut undeclared = value.clone();
    undeclared["entry"][last]["resource"]
        .as_object_mut()
        .unwrap()
        .remove("meta");
    assert!(validate_request(&undeclared).is_ok());
    assert!(validate_request_eval(&undeclared, codes.eval()).is_err());
}

#[test]
fn eval_requires_profiles_on_responses_subscriptions_and_notified_responses() {
    let codes = codes();
    let request_value = request();
    let parsed = validate_request_eval(&request_value, codes.eval()).unwrap();
    let response_value = response();
    assert!(validate_response_eval(
        &response_value,
        &parsed,
        ResponseContext::default(),
        codes.eval()
    )
    .is_ok());
    let mut undeclared = response_value.clone();
    undeclared["entry"][0]["resource"]
        .as_object_mut()
        .unwrap()
        .remove("meta");
    assert!(validate_response(&undeclared, &parsed, ResponseContext::default()).is_ok());
    assert_eq!(
        validate_response_eval(
            &undeclared,
            &parsed,
            ResponseContext::default(),
            codes.eval()
        )
        .err(),
        Some(Error::Profile("profile-claimresponse"))
    );

    let subscription = json!({
        "resourceType": "Subscription", "status": "requested",
        "reason": "Receive changes to prior authorizations.", "criteria": TOPIC,
        "_criteria": {"extension": [{"url": format!("{BACKPORT}backport-filter-criteria"), "valueString": "org-identifier=sample-clinic"}]},
        "channel": {"type": "rest-hook", "endpoint": "https://example.test/callback", "payload": "application/fhir+json",
            "_payload": {"extension": [{"url": format!("{BACKPORT}backport-payload-content"), "valueCode": "full-resource"}]}}
    });
    assert_eq!(
        validate_subscription(&subscription, &["sample-clinic"]),
        Ok(())
    );
    assert_eq!(
        validate_subscription_eval(&subscription, &["sample-clinic"], codes.eval()),
        Err(Error::Profile("profile-subscription"))
    );
    let mut declared = subscription.clone();
    declared["meta"] = json!({"profile": [format!("{PAS}profile-subscription|2.2.1")]});
    assert_eq!(
        validate_subscription_eval(&declared, &["sample-clinic"], codes.eval()),
        Ok(())
    );
    declared["meta"] = json!({"profile": [format!("{PAS}profile-subscription|2.0.1")]});
    assert!(validate_subscription_eval(&declared, &["sample-clinic"], codes.eval()).is_err());

    let event = |payload: Value| {
        json!({
            "resourceType": "Bundle", "type": "history", "timestamp": "2026-07-06T09:07:00-07:00",
            "entry": [
                {"fullUrl": "https://example.test/fhir/Parameters/status", "resource": {
                    "resourceType": "Parameters", "parameter": [
                        {"name": "topic", "valueCanonical": TOPIC},
                        {"name": "type", "valueCode": "event-notification"},
                        {"name": "subscription", "valueReference": {"reference": "Subscription/notify"}},
                        {"name": "notification-event", "part": [
                            {"name": "event-number", "valueString": "1"},
                            {"name": "focus", "valueReference": {"reference": "https://example.test/fhir/Bundle/response"}}
                        ]}
                    ]
                }},
                {"fullUrl": "https://example.test/fhir/Bundle/response", "resource": payload}
            ]
        })
    };
    let check = |payload: &Value| {
        validate_response_eval(payload, &parsed, ResponseContext::default(), codes.eval())
            .map(|_| ())
    };
    assert_eq!(
        validate_notification_eval(
            &event(response()),
            "Subscription/notify",
            check,
            codes.eval()
        ),
        Ok(())
    );
    let mut bare = response();
    bare.as_object_mut().unwrap().remove("meta");
    assert!(validate_notification(&event(bare.clone()), "Subscription/notify", |_| Ok(())).is_ok());
    assert_eq!(
        validate_notification_eval(
            &event(bare),
            "Subscription/notify",
            |_| Ok(()),
            codes.eval()
        ),
        Err(Error::Profile("profile-pas-response-bundle"))
    );
}

fn update_request() -> (Value, usize) {
    let mut value = request();
    let mut previous = value["entry"][0].clone();
    previous["fullUrl"] = json!("https://example.test/fhir/Claim/previous");
    previous["resource"]["id"] = json!("previous");
    value["entry"][0]["resource"]["meta"]["profile"][0] =
        json!(format!("{PAS}profile-claim-update"));
    value["entry"][0]["resource"]["related"] = json!([{
        "claim": {"reference": "Claim/previous"},
        "relationship": {"coding": [{"system": "http://terminology.hl7.org/CodeSystem/ex-relatedclaimrelationship", "code": "prior"}]}
    }]);
    value["entry"].as_array_mut().unwrap().push(previous);
    let last = value["entry"].as_array().unwrap().len() - 1;
    (value, last)
}

fn add_entry(value: &mut Value, url: &str, resource: Value) {
    value["entry"]
        .as_array_mut()
        .unwrap()
        .push(json!({"fullUrl": url, "resource": resource}));
}

#[test]
fn eval_checks_the_updated_claims_own_provider_and_coverage() {
    let codes = codes();
    let (base, last) = update_request();
    assert!(validate_request_eval(&base, codes.eval()).is_ok());

    // A distinct provider on the updated Claim gets the same role profile check.
    let mut provider = base.clone();
    let index = entry_index(&provider, "Organization/provider");
    let mut other = provider["entry"][index]["resource"].clone();
    other["id"] = json!("provider-two");
    other.as_object_mut().unwrap().remove("meta");
    add_entry(
        &mut provider,
        "https://example.test/fhir/Organization/provider-two",
        other,
    );
    provider["entry"][last]["resource"]["provider"] =
        json!({"reference": "Organization/provider-two"});
    assert!(validate_request(&provider).is_ok());
    assert_eq!(
        validate_request_eval(&provider, codes.eval()).err(),
        Some(Error::Profile("profile-requestor"))
    );

    // So does a distinct coverage.
    let mut coverage = base.clone();
    let index = entry_index(&coverage, "Coverage/coverage");
    let mut other = coverage["entry"][index]["resource"].clone();
    other["id"] = json!("coverage-two");
    other.as_object_mut().unwrap().remove("meta");
    add_entry(
        &mut coverage,
        "https://example.test/fhir/Coverage/coverage-two",
        other,
    );
    coverage["entry"][last]["resource"]["insurance"][0]["coverage"] =
        json!({"reference": "Coverage/coverage-two"});
    assert!(validate_request(&coverage).is_ok());
    assert_eq!(
        validate_request_eval(&coverage, codes.eval()).err(),
        Some(Error::Profile("profile-coverage"))
    );
}

#[test]
fn eval_refuses_unsupported_claim_nesting_and_malformed_collections() {
    let codes = codes();
    let (base, last) = update_request();

    // The updated Claim may not itself be an update: its predecessor is outside the Bundle.
    let mut chain = base.clone();
    chain["entry"][last]["resource"]["related"] = json!([{
        "claim": {"reference": "https://example.test/fhir/Claim/older"},
        "relationship": {"coding": [{"system": "http://terminology.hl7.org/CodeSystem/ex-relatedclaimrelationship", "code": "prior"}]}
    }]);
    chain["entry"][last]["resource"]["meta"]["profile"][0] =
        json!(format!("{PAS}profile-claim-update"));
    assert!(validate_request(&chain).is_ok());
    assert_eq!(
        validate_request_eval(&chain, codes.eval()).err(),
        Some(Error::Profile("Claim update chain"))
    );

    // A Claim inside contained resources is never walked, so it is refused.
    let mut contained = request();
    let mut nested = contained["entry"][0]["resource"].clone();
    nested["id"] = json!("nested");
    nested.as_object_mut().unwrap().remove("meta");
    nested["diagnosis"][0]["diagnosisCodeableConcept"]["coding"][0]["code"] = json!("Q99.99");
    contained["entry"][0]["resource"]["contained"] = json!([nested]);
    assert_eq!(
        validate_request_eval(&contained, codes.eval()).err(),
        Some(Error::Profile("nested Claim"))
    );

    // A non-array `item` on the updated Claim is malformed, not empty.
    let mut items = base.clone();
    items["entry"][last]["resource"]["item"] = items["entry"][last]["resource"]["item"][0].clone();
    assert_eq!(
        validate_request_eval(&items, codes.eval()).err(),
        Some(Error::Missing("item"))
    );
    let mut diagnoses = request();
    diagnoses["entry"][0]["resource"]["diagnosis"] = json!({"sequence": 1});
    assert!(validate_request_eval(&diagnoses, codes.eval()).is_err());
}

#[test]
fn eval_checks_profiles_and_codes_of_claims_carried_in_responses() {
    let codes = codes();
    let request_value = request();
    let parsed = validate_request_eval(&request_value, codes.eval()).unwrap();
    let mut response_value = response();
    let mut claim = request_value["entry"][0]["resource"].clone();
    claim["id"] = json!("copy");
    claim.as_object_mut().unwrap().remove("meta");
    add_entry(
        &mut response_value,
        "https://example.test/fhir/Claim/copy",
        claim.clone(),
    );
    assert_eq!(
        validate_response_eval(
            &response_value,
            &parsed,
            ResponseContext::default(),
            codes.eval()
        )
        .err(),
        Some(Error::Profile("profile-claim"))
    );
    let last = response_value["entry"].as_array().unwrap().len() - 1;
    response_value["entry"][last]["resource"]["meta"] =
        json!({"profile": [format!("{PAS}profile-claim")]});
    response_value["entry"][last]["resource"]["diagnosis"][0]["diagnosisCodeableConcept"]
        ["coding"][0]["code"] = json!("Q99.99");
    assert_eq!(
        validate_response_eval(
            &response_value,
            &parsed,
            ResponseContext::default(),
            codes.eval()
        )
        .err(),
        Some(Error::Terminology("ICD-10-CM unknown"))
    );
}

/// An unprofiled Claim with only text for its diagnosis and product: nothing in evaluation mode
/// would accept it if it were checked.
fn unchecked_claim(request_value: &Value) -> Value {
    let mut claim = request_value["entry"][0]["resource"].clone();
    claim.as_object_mut().unwrap().remove("meta");
    claim["id"] = json!("hidden");
    claim["diagnosis"] = json!([{"sequence": 1, "diagnosisCodeableConcept": {"text": "made up"}}]);
    claim["item"][0]["productOrService"] = json!({"text": "anything"});
    claim
}

/// A collection Bundle holding `resource` at `url`.
fn inner_bundle(url: &str, resource: Value) -> Value {
    json!({
        "resourceType": "Bundle",
        "type": "collection",
        "entry": [{"fullUrl": url, "resource": resource}]
    })
}

#[test]
fn eval_refuses_claims_nested_anywhere_but_the_top_level() {
    // Regression: only `contained` and top-level entries were searched for Claims, so an
    // unprofiled, uncoded Claim inside a nested Bundle entry passed strict evaluation.
    let codes = codes();
    let request_value = request();
    let hidden = unchecked_claim(&request_value);
    let claim_url = "https://example.test/fhir/Claim/hidden";

    let mut nested = request_value.clone();
    add_entry(
        &mut nested,
        "https://example.test/fhir/Bundle/inner",
        inner_bundle(claim_url, hidden.clone()),
    );
    assert!(validate_request(&nested).is_ok());
    assert_eq!(
        validate_request_eval(&nested, codes.eval()).err(),
        Some(Error::Profile("nested Claim"))
    );

    // Two levels down.
    let mut deeper = request_value.clone();
    add_entry(
        &mut deeper,
        "https://example.test/fhir/Bundle/outer",
        inner_bundle(
            "https://example.test/fhir/Bundle/inner",
            inner_bundle(claim_url, hidden.clone()),
        ),
    );
    assert_eq!(
        validate_request_eval(&deeper, codes.eval()).err(),
        Some(Error::Profile("nested Claim"))
    );

    // Contained in the predecessor carried by an update.
    let (update, last) = update_request();
    assert!(validate_request_eval(&update, codes.eval()).is_ok());
    let mut in_previous = update.clone();
    in_previous["entry"][last]["resource"]["contained"] = json!([hidden.clone()]);
    assert_eq!(
        validate_request_eval(&in_previous, codes.eval()).err(),
        Some(Error::Profile("nested Claim"))
    );

    // The same Claim nested in a response Bundle.
    let parsed = validate_request_eval(&request_value, codes.eval()).unwrap();
    let respond = |response_value: &Value| {
        validate_response_eval(
            response_value,
            &parsed,
            ResponseContext::default(),
            codes.eval(),
        )
        .map(|_| ())
    };
    assert_eq!(respond(&response()), Ok(()));
    let mut response_value = response();
    add_entry(
        &mut response_value,
        "https://example.test/fhir/Bundle/inner",
        inner_bundle(claim_url, hidden.clone()),
    );
    assert_eq!(
        respond(&response_value),
        Err(Error::Profile("nested Claim"))
    );
    let mut in_response = response();
    in_response["entry"][0]["resource"]["contained"] = json!([hidden]);
    assert_eq!(respond(&in_response), Err(Error::Profile("nested Claim")));
}

fn request_entry(value: &Value, url_suffix: &str) -> Value {
    value["entry"][entry_index(value, url_suffix)].clone()
}

/// A response carrying copies of the request's Claims (`claims`) and of their provider and
/// coverage entries.
fn carrying(request_value: &Value, claims: &[&str]) -> Value {
    let mut response_value = response();
    for suffix in claims
        .iter()
        .copied()
        .chain(["Organization/provider", "Coverage/coverage"])
    {
        let entry = request_entry(request_value, suffix);
        response_value["entry"].as_array_mut().unwrap().push(entry);
    }
    response_value
}

#[test]
fn eval_gives_every_claim_carried_in_a_response_an_explicit_disposition() {
    // Regression: carried Claims got profile and code checks only, so an unrelated Claim with an
    // unchecked provider passed strict evaluation.
    let codes = codes();
    let check = |request_value: &Value, response_value: &Value| {
        let parsed = validate_request_eval(request_value, codes.eval()).unwrap();
        validate_response_eval(
            response_value,
            &parsed,
            ResponseContext::default(),
            codes.eval(),
        )
        .map(|_| ())
    };
    let ordinary = |request_value: &Value, response_value: &Value| {
        let parsed = validate_request(request_value).unwrap();
        validate_response(response_value, &parsed, ResponseContext::default()).map(|_| ())
    };
    let request_value = request();

    // Valid: a response that refers back to the request without carrying a Claim.
    assert_eq!(check(&request_value, &response()), Ok(()));
    let mut by_identifier = response();
    by_identifier["entry"][0]["resource"]["request"] =
        json!({"identifier": request_value["entry"][0]["resource"]["identifier"][0].clone()});
    assert_eq!(check(&request_value, &by_identifier), Ok(()));

    // Valid: an exact copy of the request Claim with copies of its parties.
    let copied = carrying(&request_value, &["Claim/request"]);
    assert_eq!(check(&request_value, &copied), Ok(()));

    // Valid: a supported update, carried with the Claim it replaces.
    let (update, _) = update_request();
    let updated = carrying(&update, &["Claim/request", "Claim/previous"]);
    assert_eq!(check(&update, &updated), Ok(()));

    // An unrelated Claim, or a changed copy, was never validated by the request.
    let mut unrelated = copied.clone();
    let mut other = request_entry(&request_value, "Claim/request");
    other["fullUrl"] = json!("https://example.test/fhir/Claim/other");
    other["resource"]["id"] = json!("other");
    unrelated["entry"].as_array_mut().unwrap().push(other);
    assert!(ordinary(&request_value, &unrelated).is_ok());
    assert_eq!(
        check(&request_value, &unrelated),
        Err(Error::ClaimCorrelation)
    );
    let mut changed = copied.clone();
    let index = entry_index(&changed, "Claim/request");
    changed["entry"][index]["resource"]["created"] = json!("2026-07-06T10:00:00-07:00");
    assert_eq!(
        check(&request_value, &changed),
        Err(Error::ClaimCorrelation)
    );

    // Wrong provider and coverage profiles on the copy's response-local targets.
    for (suffix, name) in [
        ("Organization/provider", "profile-requestor"),
        ("Coverage/coverage", "profile-coverage"),
    ] {
        let mut value = copied.clone();
        let index = entry_index(&value, suffix);
        value["entry"][index]["resource"]["meta"] =
            json!({"profile": [format!("{PAS}profile-insurer")]});
        assert!(ordinary(&request_value, &value).is_ok(), "{suffix}");
        assert_eq!(
            check(&request_value, &value),
            Err(Error::Profile(name)),
            "{suffix}"
        );
    }

    // Response-local party data that differs from the validated request.
    for suffix in [
        "Organization/provider",
        "Coverage/coverage",
        "Patient/patient",
    ] {
        let mut value = copied.clone();
        let index = entry_index(&value, suffix);
        value["entry"][index]["resource"]["text"] = json!({"status": "generated", "div": "<div xmlns=\"http://www.w3.org/1999/xhtml\">x</div>"});
        assert_eq!(
            check(&request_value, &value),
            Err(Error::ClaimCorrelation),
            "{suffix}"
        );
    }

    // The update without the Claim it replaces, and with a different one.
    let missing = carrying(&update, &["Claim/request"]);
    assert_eq!(check(&update, &missing), Err(Error::ClaimCorrelation));
    let mut mismatched = updated.clone();
    let index = entry_index(&mismatched, "Claim/previous");
    mismatched["entry"][index]["resource"]["created"] = json!("2026-07-01T10:00:00-07:00");
    assert_eq!(check(&update, &mismatched), Err(Error::ClaimCorrelation));
    // A replaced Claim carried without its update.
    let orphan = carrying(&update, &["Claim/previous"]);
    assert_eq!(check(&update, &orphan), Err(Error::ClaimCorrelation));

    // An overlong update chain.
    let mut chain = updated.clone();
    let index = entry_index(&chain, "Claim/previous");
    chain["entry"][index]["resource"]["meta"]["profile"][0] =
        json!(format!("{PAS}profile-claim-update"));
    chain["entry"][index]["resource"]["related"] = json!([{
        "claim": {"reference": "https://example.test/fhir/Claim/older"},
        "relationship": {"coding": [{"system": "http://terminology.hl7.org/CodeSystem/ex-relatedclaimrelationship", "code": "prior"}]}
    }]);
    assert_eq!(
        check(&update, &chain),
        Err(Error::Profile("Claim update chain"))
    );

    // A copy of a plain request may not bring a predecessor of its own.
    let mut extra = copied.clone();
    let mut previous = request_entry(&update, "Claim/previous");
    previous["resource"]["identifier"][0]["value"] = json!("unrelated-previous");
    extra["entry"].as_array_mut().unwrap().push(previous);
    assert_eq!(check(&request_value, &extra), Err(Error::ClaimCorrelation));
}
