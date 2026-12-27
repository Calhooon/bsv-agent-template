use super::*;

#[test]
fn the_manifest_states_the_price_that_is_charged_and_who_charges_it() {
    let key = format!("{:064x}", 1u8);
    let manifest = manifest(&key).unwrap();
    let identity = PrivateKey::from_hex(&key).unwrap().public_key().to_hex();
    assert_eq!(manifest["serverIdentityKey"], identity);
    assert_eq!(manifest["authEndpoint"], "/.well-known/auth");
    assert_eq!(manifest["contact"], OPERATOR_CONTACT);
    let paid = &manifest["endpoints"].as_array().unwrap();
    let paid = paid.iter().find(|route| route["path"] == "/paid").unwrap();
    assert_eq!(paid["payment"]["satoshis"], PAID_ENDPOINT_PRICE);
}

#[test]
fn an_agent_name_the_ledger_refuses_does_not_build() {
    for c in '\0'..='\u{17f}' {
        let taken = c != '#' && !c.is_control();
        assert_eq!(is_ledger_label(&format!("a{c}b")), taken, "{c:?}");
        assert_eq!(is_ledger_label(&format!("a{c}")), taken, "{c:?}");
    }
}

#[test]
fn a_key_that_cannot_be_used_is_told_without_its_text() {
    let err = manifest("not a key").unwrap_err().to_string();
    assert_eq!(err, "SERVER_PRIVATE_KEY gives no key");
}
