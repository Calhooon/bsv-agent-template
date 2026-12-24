use super::*;

#[test]
fn the_manifest_states_the_price_that_is_charged_and_who_charges_it() {
    let key = format!("{:064x}", 1u8);
    let manifest = manifest(&key).unwrap();
    let identity = PrivateKey::from_hex(&key).unwrap().public_key().to_hex();
    assert_eq!(manifest["serverIdentityKey"], identity);
    assert_eq!(manifest["authEndpoint"], "/.well-known/auth");
    let paid = &manifest["endpoints"].as_array().unwrap();
    let paid = paid.iter().find(|route| route["path"] == "/paid").unwrap();
    assert_eq!(paid["payment"]["satoshis"], PAID_ENDPOINT_PRICE);
}
