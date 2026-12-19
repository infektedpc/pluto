//! Crypto depth round R14 differential tests (Erin
//! 2026-12-18 "continue to do rounds and rounds of js
//! api's"; ranking + audit in tok-js/docs/WEB-API-NEXT.md
//! — Crypto/SubtleCrypto depth 65). One shared family
//! file (src/bindings/crypto_family.js, QuickJS via
//! api178.rs, tok-js prelude part 26) over the Rust host
//! core in bindings/subtle.rs, identical in both engines.
//!
//! Known-answer vectors: digest/HMAC/HKDF/PBKDF2 from the
//! RFCs, AES-GCM/CBC/CTR from NIST SP 800-38A/D, AES-KW
//! from RFC 3394, and fixed EC/RSA/Ed25519/X25519 keys
//! captured from Node 24 WebCrypto (deterministic
//! captures: ECDSA/PSS verify, OAEP decrypt with label,
//! RSASSA/Ed25519 sign byte-exact, ECDH/X25519 deriveBits,
//! spki/pkcs8/raw/jwk exports byte-exact). generateKey is
//! asserted for shape/usages only — nondeterministic key
//! material is never compared across engines.

use std::sync::Mutex;

use pluto_js::{EvalKind, JsEngine, JsValue, RealmConfig, TabJs, TokJsRealm};

static LOCK: Mutex<()> = Mutex::new(());

fn realm() -> (std::sync::MutexGuard<'static, ()>, TokJsRealm) {
    let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    (guard, TokJsRealm::new().expect("claim tok-js realm"))
}

const DIFF_DOC: &str = "<!doctype html><html><head><title>Test Page</title></head><body><div id=a>hello</div></body></html>";

fn diff_host() -> pluto_js::bindings::test_host::TestHost {
    pluto_js::bindings::test_host::TestHost::from_html(DIFF_DOC)
}

struct OriginBackend;
impl pluto_js::bindings::fetch::FetchBackend for OriginBackend {
    fn document_origin(&self) -> Option<pluto_ipc::Origin> {
        Some(pluto_ipc::Origin::from_url("https://example.com/"))
    }
    fn start_fetch(
        &self,
        request: pluto_js::bindings::fetch::FetchRequest,
        done: std::sync::mpsc::Sender<pluto_js::bindings::fetch::FetchCompletion>,
    ) {
        if request.url.ends_with("/w.js") {
            let _ = done.send(pluto_js::bindings::fetch::FetchCompletion {
                id: request.id,
                result: Ok(pluto_js::bindings::fetch::FetchResponse {
                    status: 200,
                    status_text: "OK".into(),
                    headers: vec![("content-type".into(), "text/javascript".into())],
                    body: WORKER_SCRIPT.as_bytes().to_vec(),
                    response_type: pluto_js::bindings::fetch::ResponseType::Basic,
                }),
            });
            return;
        }
        let _ = done.send(pluto_js::bindings::fetch::FetchCompletion {
            id: request.id,
            result: Err(pluto_js::bindings::fetch::FetchError::Network(
                "no network".into(),
            )),
        });
    }
}

fn diff_wrap(script: &str) -> String {
    format!(
        "(function () {{ try {{ var __r = (function () {{ {script} }})(); \
         return 'ok:' + String(__r); }} catch (e) {{ \
         return 'throw:' + (e && e.name) + ':' + (e && e.message) + \
         ':' + (e && e.code); }} }})()"
    )
}

fn diff_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let value = tab
        .eval_value(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = tab.take_console_lines();
    format!("{value:?}|{console:?}")
}

fn tok_setup(realm: &mut TokJsRealm) {
    realm.set_dom_host(Box::new(diff_host()));
    realm.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    realm.set_visible(true);
    realm.take_script_errors();
    realm.take_console_lines();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
}

fn tok_teardown(realm: &mut TokJsRealm) {
    realm.set_virtual_clock(false);
    realm.reset_timers();
    realm.reset_observers_custom_elements_selection();
    let _ = realm.eval_expr("__plutoResetStageL()");
    realm.clear_fetch_backend();
    realm.clear_dom_host();
}

fn diff_tok(realm: &mut TokJsRealm, script: &str) -> String {
    tok_setup(realm);
    realm.set_virtual_clock(false);
    let value = realm
        .eval_expr(&diff_wrap(script))
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let console = realm.take_console_lines();
    tok_teardown(realm);
    format!("{value:?}|{console:?}")
}

const HELPERS: &str = r##"
var V = {"P-256":{"jwkPriv":{"key_ops":["sign"],"ext":true,"kty":"EC","x":"AtAgpTmS5rTw4B9XmhanJNCJL92hUatDt7I_Cj_W1-4","y":"VVBanbDceeWEXWt7_yqOLilTYqrCvXDWV_jCkUsWqhg","crv":"P-256","d":"kiqV2lCyJCvjnr6FYetP2xaRladwSAVxA_xu0UW2cMY"},"jwkPub":{"key_ops":["verify"],"ext":true,"kty":"EC","x":"AtAgpTmS5rTw4B9XmhanJNCJL92hUatDt7I_Cj_W1-4","y":"VVBanbDceeWEXWt7_yqOLilTYqrCvXDWV_jCkUsWqhg","crv":"P-256"},"spki":"3059301306072a8648ce3d020106082a8648ce3d0301070342000402d020a53992e6b4f0e01f579a16a724d0892fdda151ab43b7b23f0a3fd6d7ee55505a9db0dc79e5845d6b7bff2a8e2e295362aac2bd70d657f8c2914b16aa18","pkcs8":"308187020100301306072a8648ce3d020106082a8648ce3d030107046d306b0201010420922a95da50b2242be39ebe8561eb4fdb169195a77048057103fc6ed145b670c6a1440342000402d020a53992e6b4f0e01f579a16a724d0892fdda151ab43b7b23f0a3fd6d7ee55505a9db0dc79e5845d6b7bff2a8e2e295362aac2bd70d657f8c2914b16aa18","raw":"0402d020a53992e6b4f0e01f579a16a724d0892fdda151ab43b7b23f0a3fd6d7ee55505a9db0dc79e5845d6b7bff2a8e2e295362aac2bd70d657f8c2914b16aa18","sig":"f90fae0eb95d59101bf692341bef83442fced1b2de962d7607534487b11973c7b95a87082507463f564dbe1dbf07cc91384de47059ea9c47cfdb36124eb31f28","hash":"SHA-256","ecdh":{"priv1":{"key_ops":["deriveBits"],"ext":true,"kty":"EC","x":"pL6lH-ba7GBgRcAlttmGc6psaNevnpjFpqiNNJe8X5M","y":"w2XTO7Zn9H1YvLSrUG4DDD3WPtl2hoRT5NnCGuYDNuQ","crv":"P-256","d":"J4kGGjVPn6dCTypXO-UcU4Mps1mroUa4vIAs7hdBI1k"},"pub2":{"key_ops":[],"ext":true,"kty":"EC","x":"QrCxnq9vJIR7kGPJpYK5IrikjHkELzDaphw0mYmqXQ0","y":"DUT8ksMtryYDY85nuig-fd6rdOV40-oqvO4ILXQo3GU","crv":"P-256"},"bits":"3d1d56f9cda3e2e3854b9d1ff275ab2acd7e00225d34b7ce394e3726b9e3b5f5"}},"P-384":{"jwkPriv":{"key_ops":["sign"],"ext":true,"kty":"EC","x":"kbqUpLDqrRNeCMe8gk0x_gjGtRQ2XvacxI30rIxeMuE13JjG-N49Fcz_R1lOWogZ","y":"g6DBdOWosJapIz8MFD7vIxe4eUi-_vUzFPod_hiU3ENn0x4SCTDllUL10tlsbuAP","crv":"P-384","d":"4kkIXOuendOaNnPUeIFfDinotct7m80iK0i7ph6DsgsSIsr4WQVZMEzDPbu_SzCd"},"jwkPub":{"key_ops":["verify"],"ext":true,"kty":"EC","x":"kbqUpLDqrRNeCMe8gk0x_gjGtRQ2XvacxI30rIxeMuE13JjG-N49Fcz_R1lOWogZ","y":"g6DBdOWosJapIz8MFD7vIxe4eUi-_vUzFPod_hiU3ENn0x4SCTDllUL10tlsbuAP","crv":"P-384"},"spki":"3076301006072a8648ce3d020106052b810400220362000491ba94a4b0eaad135e08c7bc824d31fe08c6b514365ef69cc48df4ac8c5e32e135dc98c6f8de3d15ccff47594e5a881983a0c174e5a8b096a9233f0c143eef2317b87948befef53314fa1dfe1894dc4367d31e120930e59542f5d2d96c6ee00f","pkcs8":"3081b6020100301006072a8648ce3d020106052b8104002204819e30819b0201010430e249085ceb9e9dd39a3673d478815f0e29e8b5cb7b9bcd222b48bba61e83b20b1222caf8590559304cc33dbbbf4b309da1640362000491ba94a4b0eaad135e08c7bc824d31fe08c6b514365ef69cc48df4ac8c5e32e135dc98c6f8de3d15ccff47594e5a881983a0c174e5a8b096a9233f0c143eef2317b87948befef53314fa1dfe1894dc4367d31e120930e59542f5d2d96c6ee00f","raw":"0491ba94a4b0eaad135e08c7bc824d31fe08c6b514365ef69cc48df4ac8c5e32e135dc98c6f8de3d15ccff47594e5a881983a0c174e5a8b096a9233f0c143eef2317b87948befef53314fa1dfe1894dc4367d31e120930e59542f5d2d96c6ee00f","sig":"5e42f6bc3ae6972fe955e137331972505693b3ffd33551764bfafb647f7d58dbe686d5f75e36de1eead1b73955eea80096a201b9ea0d4d2ac208d0ef9483441dce38a41773772ec638753e39da29bdb56656c4aed8448d49c03124ca8fd4c5ad","hash":"SHA-384","ecdh":{"priv1":{"key_ops":["deriveBits"],"ext":true,"kty":"EC","x":"XpAhJfOTj7VcG97W-UkdabsJGNbk8T_JkKQsdieqdYfiVkUrORpnfqrraCvs1UaB","y":"6fb65OPr4161bp2fTuZ4SN2_lFAEzjHINliH0TwYLTC4HNyIXH7S1wcu1UK64aPg","crv":"P-384","d":"qGtuGkqhB_s6DDAoYjBCvab2ghStayjDykWuEd8XUzwhZlsiXa8LH_1d8utEQigM"},"pub2":{"key_ops":[],"ext":true,"kty":"EC","x":"MeMVXMJuMwj1r3beLGLGIA_rHttww35J_qEd63evveHUpeLUo9-gP3n6EWF2aIng","y":"pC-Rh2pjC75pC2XlFiI-vZpM-BPq-NZCRKRVV8rAV2H9ueseoJoYSW_1lo9smU8t","crv":"P-384"},"bits":"4155902d2be2fc5e4df3ced00e14697ca670ff3eaac9dad9aef0eedc242452fec64133cc2db818d1c55aeb53cc95ae7e"}},"P-521":{"jwkPriv":{"key_ops":["sign"],"ext":true,"kty":"EC","x":"AX3-6S3c3U3ynkWREL5-hpeEERQs8uxoPa5wlBLrpplNB-eC5stvrVtN8Uzcyzjd_Z9x1Y0WujRKTXCs0-L2XePK","y":"ADSwASf1uylDUsxKGslIIk4WrdumLNF3mmH4CWHCkSClHNdYuT0NwE6xsboQt8qtCbJK_RT_UfMAwdPdaeXwaCbS","crv":"P-521","d":"AToqCLtsisFSnWIzDDInCEPf8S5YjrOY3oW9h-crloLvOx1QdJp1Ru_ORQFoShPhXJ0TKu6_lh-wNw3YhQR_19Bd"},"jwkPub":{"key_ops":["verify"],"ext":true,"kty":"EC","x":"AX3-6S3c3U3ynkWREL5-hpeEERQs8uxoPa5wlBLrpplNB-eC5stvrVtN8Uzcyzjd_Z9x1Y0WujRKTXCs0-L2XePK","y":"ADSwASf1uylDUsxKGslIIk4WrdumLNF3mmH4CWHCkSClHNdYuT0NwE6xsboQt8qtCbJK_RT_UfMAwdPdaeXwaCbS","crv":"P-521"},"spki":"30819b301006072a8648ce3d020106052b810400230381860004017dfee92ddcdd4df29e459110be7e86978411142cf2ec683dae709412eba6994d07e782e6cb6fad5b4df14cdccb38ddfd9f71d58d16ba344a4d70acd3e2f65de3ca0034b00127f5bb294352cc4a1ac948224e16addba62cd1779a61f80961c29120a51cd758b93d0dc04eb1b1ba10b7caad09b24afd14ff51f300c1d3dd69e5f06826d2","pkcs8":"3081ee020100301006072a8648ce3d020106052b810400230481d63081d30201010442013a2a08bb6c8ac1529d62330c32270843dff12e588eb398de85bd87e72b9682ef3b1d50749a7546efce4501684a13e15c9d132aeebf961fb0370dd885047fd7d05da181890381860004017dfee92ddcdd4df29e459110be7e86978411142cf2ec683dae709412eba6994d07e782e6cb6fad5b4df14cdccb38ddfd9f71d58d16ba344a4d70acd3e2f65de3ca0034b00127f5bb294352cc4a1ac948224e16addba62cd1779a61f80961c29120a51cd758b93d0dc04eb1b1ba10b7caad09b24afd14ff51f300c1d3dd69e5f06826d2","raw":"04017dfee92ddcdd4df29e459110be7e86978411142cf2ec683dae709412eba6994d07e782e6cb6fad5b4df14cdccb38ddfd9f71d58d16ba344a4d70acd3e2f65de3ca0034b00127f5bb294352cc4a1ac948224e16addba62cd1779a61f80961c29120a51cd758b93d0dc04eb1b1ba10b7caad09b24afd14ff51f300c1d3dd69e5f06826d2","sig":"0131a56ac4847b38b70a9678f1bad4be73f4bbe1d1986aeec8ea1c681ea7b9a6ba8ab27ece28b1f6099637e9cccfa7ff18c7d13229d89020decd94a71105a6686eab0004cf2cc3d0d7cebe30b51b1ad3257d27faaef1c81370e71006e1c4def0f86c2ad8e27be66e323615963d0a180f6bd33b48781f69fffee09cd1511cb9d7331b3062","hash":"SHA-512","ecdh":{"priv1":{"key_ops":["deriveBits"],"ext":true,"kty":"EC","x":"ARsQ1E0iazHRtkQ9cE-EBfls63vftTDFVMASUYp8g1pJ5xOhLsfcyIoEolxjPjfwRdH2IxG6EXs9Z2iZv2c_jr7w","y":"ACbt8v9x3PKQgBe8FMPb2bXsdP0Ak9o4FwkYWWNt0_aJJhwi8TwnCgS6Tj4ltjwcyTWj5t9m86ShT0r3yvY120tA","crv":"P-521","d":"AWyQaQIpajtnQWqsGuj18LBsYDdiGJ50W_nM2OUy4cSXXMaDLqBHklv-NUviddcsYBSaB3oBrEdpON6bRs5GVINl"},"pub2":{"key_ops":[],"ext":true,"kty":"EC","x":"AJU49JFTUzGsNUgGwHsXKb_0KS_sTmPxNipz2X2gHobRtjeZMMqekDCn00gqCerB8fSw3665_75clBWNg9DC0Nu2","y":"AZHc0zEm0fmt0a0ZPEd1WjaDxfaweIqoSYGaJoO-3KuRkmziEuskyPUcJV0kLyBkw1u3tjh-HdJgRu85LStFrInx","crv":"P-521"},"bits":"008b2121b17c6a8df99eb17c8e22b0caf48f9b78686a37d1b5ac7e7d7c7308421e13cf170ff9547d43f3b661d9f79577e3dfd18e7e2b79a30b52015f230c9a55f3f7"}},"rsa":{"jwkPriv":{"key_ops":["decrypt","unwrapKey"],"ext":true,"alg":"RSA-OAEP-256","kty":"RSA","n":"xp9AuU7D83aGSlP6Q9OGRxwcuYNvFryWf4fxkW22Xb2SSEPGQWBJrGu9bFEWnTV_nRU0iZcC_cLbkLUpWxs5jKS0-SVye2yCo4UIHDBQ4fltcc20xD3zE8ABqsx8zZBenaai0DvI8tph1PQmZXcc2blOnGAKNGZC_6U2MgN_Cd0","e":"AQAB","d":"W0ym5sdTAV2xGweBGZ5osdU1Sv0kmlHz6AloPE4vLuXOERO-VRzaoLwhpWGcwITv9RfjP3-_6z-fx-POb8eS6sg8S5LtguRSl3tt9DZX3R65to95zVFS8C6N-tkM1VrIPT_7pAtyVA_Gy9ji6wK2IM09oMCF6584KOJMhX-vJuE","p":"9wTBbQsbAYsbF9aawQN1yb6G7L4Pc-BgZyDaMO25QtEybnjofbvSUkxAkTm-jWBI3a3zrBwdthPP1JA5BjNj2Q","q":"zdgGB_PBYW2a0NyhoYHtZpTPN2bJf2qmWYOfilYY51E8epn1ajDJ3mynDx6wTEKmdwrf53J-WmzUcQJdIJLHpQ","dp":"3fvhE2xKfa2T0G1kLxY78OwOdowqeNjn6WWljxjjRv-WkZ6IWA3E6X5q-9dnvccMVGLxuvadYLYXLA_bnw3pqQ","dq":"CmV0uIYZKECO5ymdiDi1ss6lQJkSaDsMt8ysDCKZE2XI9jA8cuaP64n1ThAwu0lKewyzjk78DrkcabDC31hKeQ","qi":"539fcutRz-_YkfkcaIBQ8j7lp7TKhk29qncRYTK-AzLWcwtUW_c1ZoMeJuN1lkENnUFAB4yLhYo0GkCBxqBIMw"},"jwkPub":{"key_ops":["encrypt","wrapKey"],"ext":true,"alg":"RSA-OAEP-256","kty":"RSA","n":"xp9AuU7D83aGSlP6Q9OGRxwcuYNvFryWf4fxkW22Xb2SSEPGQWBJrGu9bFEWnTV_nRU0iZcC_cLbkLUpWxs5jKS0-SVye2yCo4UIHDBQ4fltcc20xD3zE8ABqsx8zZBenaai0DvI8tph1PQmZXcc2blOnGAKNGZC_6U2MgN_Cd0","e":"AQAB"},"spki":"30819f300d06092a864886f70d010101050003818d0030818902818100c69f40b94ec3f376864a53fa43d386471c1cb9836f16bc967f87f1916db65dbd924843c6416049ac6bbd6c51169d357f9d1534899702fdc2db90b5295b1b398ca4b4f925727b6c82a385081c3050e1f96d71cdb4c43df313c001aacc7ccd905e9da6a2d03bc8f2da61d4f42665771cd9b94e9c600a346642ffa53632037f09dd0203010001","pkcs8":"30820277020100300d06092a864886f70d0101010500048202613082025d02010002818100c69f40b94ec3f376864a53fa43d386471c1cb9836f16bc967f87f1916db65dbd924843c6416049ac6bbd6c51169d357f9d1534899702fdc2db90b5295b1b398ca4b4f925727b6c82a385081c3050e1f96d71cdb4c43df313c001aacc7ccd905e9da6a2d03bc8f2da61d4f42665771cd9b94e9c600a346642ffa53632037f09dd02030100010281805b4ca6e6c753015db11b0781199e68b1d5354afd249a51f3e809683c4e2f2ee5ce1113be551cdaa0bc21a5619cc084eff517e33f7fbfeb3f9fc7e3ce6fc792eac83c4b92ed82e452977b6df43657dd1eb9b68f79cd5152f02e8dfad90cd55ac83d3ffba40b72540fc6cbd8e2eb02b620cd3da0c085eb9f3828e24c857faf26e1024100f704c16d0b1b018b1b17d69ac10375c9be86ecbe0f73e0606720da30edb942d1326e78e87dbbd2524c409139be8d6048ddadf3ac1c1db613cfd49039063363d9024100cdd80607f3c1616d9ad0dca1a181ed6694cf3766c97f6aa659839f8a5618e7513c7a99f56a30c9de6ca70f1eb04c42a6770adfe7727e5a6cd471025d2092c7a5024100ddfbe1136c4a7dad93d06d642f163bf0ec0e768c2a78d8e7e965a58f18e346ff96919e88580dc4e97e6afbd767bdc70c5462f1baf69d60b6172c0fdb9f0de9a902400a6574b8861928408ee7299d8838b5b2cea5409912683b0cb7ccac0c22991365c8f6303c72e68feb89f54e1030bb494a7b0cb38e4efc0eb91c69b0c2df584a79024100e77f5f72eb51cfefd891f91c688050f23ee5a7b4ca864dbdaa77116132be0332d6730b545bf73566831e26e37596410d9d4140078c8b858a341a4081c6a04833","oaepCt":"0d74737f31565ac9b06f99f30f4fea3fa73a93afb7a9f4f7ec7bb6bb2fce96f1de08c651ee5e57c495fe5330802de01d4675bfe2326260f7f3a61e0964471b1da180f7beab69eb92295ff98421970be98d44920477ae345bcecc8f985a5b0b1413a606ae1f58ce4d158ebffbd034e738761b3694a661c5530a7774ed1550f212","pssSig":"4c45854364d2f3a06b7b5965331e27f64519f193033db1749cdaa5abbefed28226f746657a0092a1ba8b088929c1f3bf8f46cd436a2796734d3ed5628700006b8229191161d825bf6c0a60bf48416b00f78c4e70a96c6af91091e12b2eda4c79b28ecd3f777ecc69fbac7852248f01b6d820945d49a36141b19a7bec50d7b023","rsSig":"0047fbb9c20368f2adeaa2db72e6d1cb2894bbfbea35e9c216186f9f5facd197f5a9c28c788a746bbfdb7b4bb65938048dcd613782406780b4e73fbeba36475353a7e6d56f925c210a49fdfdd21418ff80b40c5af5c191bd92a06843bc9f0f7924c9836f5ebe9ee243e21b293680b09cb934900e1ee0bb9185a67c9eb1ae99f1"},"ed":{"jwkPriv":{"key_ops":["sign"],"ext":true,"alg":"Ed25519","kty":"OKP","crv":"Ed25519","x":"yviVglULwGfNMH324F097844QkGSExvS_OnYt6OyC1I","d":"7vaz9JcNXJawmZXw5TLy4BWX2FFc-Zp7Skgt6AhYbrY"},"jwkPub":{"key_ops":["verify"],"ext":true,"alg":"Ed25519","kty":"OKP","crv":"Ed25519","x":"yviVglULwGfNMH324F097844QkGSExvS_OnYt6OyC1I"},"spki":"302a300506032b6570032100caf89582550bc067cd307df6e05d3defce38424192131bd2fce9d8b7a3b20b52","pkcs8":"302e020100300506032b657004220420eef6b3f4970d5c96b09995f0e532f2e01597d8515cf99a7b4a482de808586eb6","raw":"caf89582550bc067cd307df6e05d3defce38424192131bd2fce9d8b7a3b20b52","sig":"15bbf7af3f5f633b899f518e34eb1b32e38ca3feafb01f63a852c467b15a7f783dc7de498e16e2332d18dba999bdbbf16e09d9701c49e514d57571665fdd400f"},"x":{"jwkPriv":{"key_ops":["deriveBits"],"ext":true,"kty":"OKP","crv":"X25519","x":"ulEqN-5hY3Arr2Q4glQKx2Gy6ExgKrs-nqQ8FNbwXRs","d":"4D1S6Uo-xrgS4Kd9UATyoGu4wS5JzCTCzrU8wCQKhVo"},"jwkPub":{"key_ops":[],"ext":true,"kty":"OKP","crv":"X25519","x":"ulEqN-5hY3Arr2Q4glQKx2Gy6ExgKrs-nqQ8FNbwXRs"},"spki":"302a300506032b656e032100ba512a37ee6163702baf643882540ac761b2e84c602abb3e9ea43c14d6f05d1b","pkcs8":"302e020100300506032b656e04220420e03d52e94a3ec6b812e0a77d5004f2a06bb8c12e49cc24c2ceb53cc0240a855a","raw":"ba512a37ee6163702baf643882540ac761b2e84c602abb3e9ea43c14d6f05d1b","pub2":{"key_ops":[],"ext":true,"kty":"OKP","crv":"X25519","x":"KFjKuyl4unLmLhPSbqzA_uHRFWxDQGEs8mo-CD8zd0U"},"bits":"7801496f8ca51cf1e8fe7dc866f78937c1aea14d33b077591304682b4806253e"},"gcmIv8":"OperationError","gcmIv16":"b69919a7534b6abfc0bf06f855755f286ed83e1dded858e00872c9","gcmIv1":"OperationError"};
var enc = new TextEncoder();
function hex(buf) {
  var u = new Uint8Array(buf), s = "";
  for (var i = 0; i < u.length; i++) {
    s += (u[i] < 16 ? "0" : "") + u[i].toString(16);
  }
  return s;
}
function unhex(text) {
  var u = new Uint8Array(text.length / 2);
  for (var i = 0; i < u.length; i++) {
    u[i] = parseInt(text.substring(i * 2, i * 2 + 2), 16);
  }
  return u;
}
function att(p) {
  return Promise.resolve(p).then(
    function () { return "ok"; },
    function (e) { return e.name; });
}
function keyInfo(k) {
  var alg = k.algorithm;
  var parts = [k.type, k.extractable, alg.name,
    k.usages.join("+")];
  if (alg.namedCurve) parts.push(alg.namedCurve);
  if (alg.length !== undefined) parts.push(alg.length);
  if (alg.hash) parts.push(alg.hash.name);
  if (alg.modulusLength !== undefined) {
    parts.push(alg.modulusLength);
    parts.push(hex(alg.publicExponent.buffer.slice(
      alg.publicExponent.byteOffset,
      alg.publicExponent.byteOffset +
        alg.publicExponent.byteLength)));
  }
  return parts.join("/");
}
function jwkInfo(j) {
  return Object.keys(j).sort().map(function (name) {
    var value = j[name];
    return name + "=" + (Array.isArray(value)
      ? value.join("+") : value);
  }).join(";");
}
"##;

fn diff_async_wrap(script: &str) -> String {
    format!(
        "globalThis.__diffOut = []; \
         (function () {{ var out = globalThis.__diffOut; \
         {HELPERS} \
         try {{ {script} }} catch (e) {{ \
         out.push('throw:' + (e && e.name) + ':' + \
         (e && e.message)); }} }})();"
    )
}

fn normalize_console(console: Vec<(String, String)>) -> Vec<(String, String)> {
    console
        .into_iter()
        .filter(|(level, _)| level != "error")
        .collect()
}

fn diff_async_quick(script: &str) -> String {
    let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
    tab.set_dom_host(Box::new(diff_host()));
    tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
    let _ = tab.eval_script(&diff_async_wrap(script), "diff.js");
    let idle = tab.run_until_idle();
    let value = tab
        .eval_value("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let errors = tab.script_errors().len();
    let console = tab.take_console_lines();
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(console),
        idle.is_ok()
    )
}

fn diff_async_tok(realm: &mut TokJsRealm, script: &str) -> String {
    tok_setup(realm);
    realm.set_virtual_clock(true);
    let _ = realm.eval(EvalKind::Classic, &diff_async_wrap(script), "diff.js");
    let _ = realm.script_task_checkpoint();
    let idle = realm.run_until_idle();
    let value = realm
        .eval_expr("__diffOut.join('|')")
        .unwrap_or_else(|e| JsValue::String(format!("host-error:{e}")));
    let errors = realm.take_script_errors().len();
    let console = realm.take_console_lines();
    tok_teardown(realm);
    format!(
        "{value:?}|{:?}|errors={errors}|idle_ok={}",
        normalize_console(console),
        idle.is_ok()
    )
}

fn run_differential(
    realm: &mut TokJsRealm,
    scripts: &[(&str, &str)],
    mode: u8,
) -> Vec<(String, String, String)> {
    let mut mismatches = Vec::new();
    for (name, script) in scripts {
        if let Ok(only) = std::env::var("DIFF_ONLY") {
            if only != *name {
                continue;
            }
        }
        let (quick, tok) = match mode {
            1 => (diff_async_quick(script), diff_async_tok(realm, script)),
            _ => (diff_quick(script), diff_tok(realm, script)),
        };
        if quick != tok {
            mismatches.push((name.to_string(), quick, tok));
        }
    }
    mismatches
}

fn report(label: &str, total: usize, mismatches: &[(String, String, String)]) {
    if mismatches.is_empty() {
        eprintln!("crypto {label}: {total}/{total} identical");
        return;
    }
    let mut msg = format!("{} {label} mismatches of {total}:", mismatches.len());
    for (name, quick, tok) in mismatches {
        msg.push_str(&format!("\n--- {name}\nquick: {quick}\ntok:   {tok}"));
    }
    panic!("{msg}");
}

const DIFF_SCRIPTS: &[(&str, &str)] = &[
    (
        "presence-shape",
        r##"
 var out = [];
 var names = ["Crypto", "SubtleCrypto", "CryptoKey"];
 for (var i = 0; i < names.length; i++) {
   var c = globalThis[names[i]];
   out.push(names[i] + ":" + typeof c + "/" + (c && c.name) +
     "/" + (c && c.length));
   var gd = Object.getOwnPropertyDescriptor(globalThis, names[i]);
   out.push(names[i] + "Desc:" + gd.enumerable + "/" +
     gd.writable + "/" + gd.configurable);
 }
 out.push("absent:" + typeof CryptoKeyPair + "/" +
   typeof crypto.timingSafeEqual);
 out.push("crypto:" + typeof crypto + "/" +
   (crypto instanceof Crypto) + "/" +
   Object.prototype.toString.call(crypto) + "/" +
   Object.getOwnPropertyNames(crypto).join(","));
 out.push("cryptoProto:" +
   Object.getOwnPropertyNames(Crypto.prototype).join(","));
 out.push("subtle:" + typeof crypto.subtle + "/" +
   (crypto.subtle instanceof SubtleCrypto) + "/" +
   Object.prototype.toString.call(crypto.subtle) + "/" +
   (crypto.subtle === crypto.subtle) + "/" +
   Object.getOwnPropertyNames(crypto.subtle).join(","));
 out.push("subtleProto:" +
   Object.getOwnPropertyNames(SubtleCrypto.prototype).join(","));
 var methods = ["encrypt","decrypt","sign","verify","digest",
   "generateKey","deriveKey","deriveBits","importKey",
   "exportKey","wrapKey","unwrapKey"];
 out.push("methods:" + methods.map(function (m) {
   var fn = SubtleCrypto.prototype[m];
   var d = Object.getOwnPropertyDescriptor(
     SubtleCrypto.prototype, m);
   return m + ":" + fn.name + "/" + fn.length + "/" +
     d.writable + "/" + d.enumerable + "/" + d.configurable;
 }).join(";"));
 out.push("keyProto:" +
   Object.getOwnPropertyNames(CryptoKey.prototype).join(","));
 var td = Object.getOwnPropertyDescriptor(
   CryptoKey.prototype, "type");
 out.push("typeDesc:" + typeof td.get + "/" + typeof td.set +
   "/" + td.enumerable + "/" + td.configurable + "/" +
   td.get.name);
 var sd = Object.getOwnPropertyDescriptor(
   Crypto.prototype, "subtle");
 out.push("subtleDesc:" + typeof sd.get + "/" +
   sd.enumerable + "/" + sd.configurable + "/" + sd.get.name);
 function t(f) {
   try { return String(f()); }
   catch (e) { return "throw:" + e.name + ":" + e.message; }
 }
 out.push("illegal:" + t(function () { return new Crypto(); }) +
   "|" + t(function () { return new SubtleCrypto(); }) +
   "|" + t(function () { return new CryptoKey(); }) +
   "|" + t(function () { return Crypto(); }));
 out.push("brand:" +
   t(function () {
     return Crypto.prototype.getRandomValues.call(
       {}, new Uint8Array(1));
   }) + "|" +
   t(function () {
     return Object.getOwnPropertyDescriptor(
       Crypto.prototype, "subtle").get.call({});
   }) + "|" +
   t(function () {
     return Object.getOwnPropertyDescriptor(
       CryptoKey.prototype, "type").get.call({});
   }) + "|" +
   t(function () {
     return Object.create(CryptoKey.prototype).type;
   }));
 return out.join(";");
"##,
    ),
    (
        "random-values-uuid",
        r##"
 var out = [];
 function t(f) {
   try { return String(f()); }
   catch (e) { return "throw:" + e.name + ":" + e.message; }
 }
 var kinds = [Int8Array, Uint8Array, Uint8ClampedArray,
   Int16Array, Uint16Array, Int32Array, Uint32Array,
   BigInt64Array, BigUint64Array];
 out.push("kinds:" + kinds.map(function (K) {
   var a = new K(4);
   return crypto.getRandomValues(a) === a;
 }).join("/"));
 var sub = new Uint8Array(new ArrayBuffer(8), 2, 4);
 out.push("sub:" + (crypto.getRandomValues(sub) === sub) +
   "/" + sub.byteLength);
 out.push("quota:" + t(function () {
     return crypto.getRandomValues(new Uint8Array(65537));
   }) + "|" + t(function () {
     return crypto.getRandomValues(new Uint8Array(65536))
       .byteLength;
   }));
 out.push("types:" + t(function () {
     return crypto.getRandomValues(new Float64Array(2));
   }) + "|" + t(function () {
     return crypto.getRandomValues(new DataView(new ArrayBuffer(4)));
   }) + "|" + t(function () {
     return crypto.getRandomValues(new ArrayBuffer(4));
   }) + "|" + t(function () {
     return crypto.getRandomValues();
   }) + "|" + t(function () {
     return crypto.getRandomValues([1, 2, 3]);
   }));
 var uuid = crypto.randomUUID();
 out.push("uuid:" + uuid.length + "/" +
   /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/
     .test(uuid) + "/" + (crypto.randomUUID() !== uuid));
 out.push("uuidBrand:" + t(function () {
   return Crypto.prototype.randomUUID.call({});
 }));
 return out.join(";");
"##,
    ),
];

const DIFF_ASYNC_SCRIPTS: &[(&str, &str)] = &[
    (
        "digest-vectors",
        r##"
 (async function () {
   var s = crypto.subtle;
   out.push("sha1:" + hex(await s.digest("SHA-1", enc.encode("abc"))));
   out.push("sha256:" + hex(await s.digest("SHA-256", enc.encode("abc"))));
   out.push("sha384:" + hex(await s.digest({name:"sha-384"}, enc.encode("abc"))));
   out.push("sha512:" + hex(await s.digest("SHA-512", enc.encode("abc"))));
   out.push("empty:" + hex(await s.digest("SHA-256", new Uint8Array(0))));
   out.push("view:" + hex(await s.digest("SHA-256",
     new Uint8Array(enc.encode("xabcy").buffer, 1, 3))));
   out.push("errors:" + await att(s.digest("MD5", enc.encode("abc"))) +
     "/" + await att(s.digest("AES-GCM", enc.encode("abc"))) +
     "/" + await att(s.digest("SHA-256")) +
     "/" + await att(s.digest()) +
     "/" + await att(s.digest("SHA-256", "abc")) +
     "/" + await att(s.digest("SHA-3", enc.encode("abc"))));
   out.push("brand:" + await att(
     SubtleCrypto.prototype.digest.call({}, "SHA-256", enc.encode("x"))));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "aes-vectors",
        r##"
 (async function () {
   var s = crypto.subtle;
   var zero16 = new Uint8Array(16);
   var gcm = await s.importKey("raw", zero16, {name:"AES-GCM"},
     true, ["encrypt","decrypt","wrapKey","unwrapKey"]);
   out.push("gcmInfo:" + keyInfo(gcm));
   var ct = await s.encrypt({name:"AES-GCM", iv:new Uint8Array(12)},
     gcm, zero16);
   out.push("gcmNist:" + hex(ct));
   out.push("gcmDec:" + hex(await s.decrypt(
     {name:"AES-GCM", iv:new Uint8Array(12)}, gcm, ct)));
   var key2 = await s.importKey("raw",
     unhex("000102030405060708090a0b0c0d0e0f"), {name:"AES-GCM"},
     true, ["encrypt","decrypt"]);
   out.push("gcmIv16:" + hex(await s.encrypt(
     {name:"AES-GCM", iv:new Uint8Array(16).fill(7),
      additionalData:enc.encode("aad")}, key2, enc.encode("hello world"))));
   var iv8ct = await s.encrypt(
     {name:"AES-GCM", iv:new Uint8Array(8).fill(3),
      additionalData:enc.encode("aad"), tagLength:96},
     key2, enc.encode("hello world"));
   out.push("gcmIv8:" + hex(await s.decrypt(
     {name:"AES-GCM", iv:new Uint8Array(8).fill(3),
      additionalData:enc.encode("aad"), tagLength:96},
     key2, iv8ct)) + "/" + iv8ct.byteLength);
   var bad = new Uint8Array(ct); bad[0] ^= 1;
   out.push("gcmErrors:" + await att(s.decrypt(
       {name:"AES-GCM", iv:new Uint8Array(12)}, gcm, bad)) +
     "/" + await att(s.encrypt(
       {name:"AES-GCM", iv:new Uint8Array(12), tagLength:40},
       gcm, zero16)) +
     "/" + await att(s.encrypt({name:"AES-GCM"}, gcm, zero16)) +
     "/" + await att(s.encrypt(
       {name:"AES-GCM", iv:new Uint8Array(0)}, gcm, zero16)));
   var cbc = await s.importKey("raw",
     unhex("2b7e151628aed2a6abf7158809cf4f3c"), {name:"AES-CBC"},
     true, ["encrypt","decrypt"]);
   var cbcCt = await s.encrypt(
     {name:"AES-CBC", iv:unhex("000102030405060708090a0b0c0d0e0f")},
     cbc, unhex("6bc1bee22e409f96e93d7e117393172a"));
   out.push("cbcNist:" + hex(cbcCt));
   out.push("cbcDec:" + hex(await s.decrypt(
     {name:"AES-CBC", iv:unhex("000102030405060708090a0b0c0d0e0f")},
     cbc, cbcCt)));
   var ctr = await s.importKey("raw",
     unhex("2b7e151628aed2a6abf7158809cf4f3c"), {name:"AES-CTR"},
     true, ["encrypt","decrypt"]);
   out.push("ctrNist:" + hex(await s.encrypt(
     {name:"AES-CTR", counter:unhex("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff"),
      length:128}, ctr,
     unhex("6bc1bee22e409f96e93d7e117393172a" +
           "ae2d8a571e03ac9c9eb76fac45af8e51"))));
   var ctr2 = await s.importKey("raw",
     unhex("000102030405060708090a0b0c0d0e0f"), {name:"AES-CTR"},
     true, ["encrypt","decrypt"]);
   out.push("ctr64:" + hex(await s.encrypt(
     {name:"AES-CTR", counter:unhex("0102030405060708ffffffffffffffff"),
      length:64}, ctr2, new Uint8Array(32))));
   out.push("ctrErrors:" + await att(s.encrypt(
       {name:"AES-CTR", counter:new Uint8Array(16), length:0},
       ctr2, zero16)) +
     "/" + await att(s.encrypt(
       {name:"AES-CTR", counter:new Uint8Array(16), length:129},
       ctr2, zero16)) +
     "/" + await att(s.encrypt(
       {name:"AES-CTR", counter:new Uint8Array(15), length:64},
       ctr2, zero16)) +
     "/" + await att(s.encrypt(
       {name:"AES-CTR", counter:new Uint8Array(16)}, ctr2, zero16)));
   var kw = await s.importKey("raw",
     unhex("000102030405060708090a0b0c0d0e0f"), {name:"AES-KW"},
     true, ["wrapKey","unwrapKey"]);
   var toWrap = await s.importKey("raw",
     unhex("00112233445566778899aabbccddeeff"), {name:"AES-GCM"},
     true, ["encrypt","decrypt"]);
   var wrapped = await s.wrapKey("raw", toWrap, kw, "AES-KW");
   out.push("kwRfc3394:" + hex(wrapped));
   var unwrapped = await s.unwrapKey("raw", wrapped, kw, "AES-KW",
     {name:"AES-GCM"}, true, ["encrypt","decrypt"]);
   out.push("kwUnwrap:" + hex(await s.exportKey("raw", unwrapped)) +
     "/" + keyInfo(unwrapped));
   out.push("kwErrors:" + await att(s.encrypt("AES-KW", kw, zero16)) +
     "/" + await att(s.importKey("raw", zero16, {name:"AES-KW"},
       true, ["encrypt"])) +
     "/" + await att(s.unwrapKey("raw", new Uint8Array(24), kw,
       "AES-KW", {name:"AES-GCM"}, true, ["encrypt"])));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "hmac-hkdf-pbkdf2",
        r##"
 (async function () {
   var s = crypto.subtle;
   var hmac = await s.importKey("raw", new Uint8Array(20).fill(0x0b),
     {name:"HMAC", hash:"SHA-256"}, true, ["sign","verify"]);
   out.push("hmacInfo:" + keyInfo(hmac));
   var sig = await s.sign("HMAC", hmac, enc.encode("Hi There"));
   out.push("hmacRfc4231:" + hex(sig));
   out.push("hmacVerify:" + await s.verify("HMAC", hmac, sig,
     enc.encode("Hi There")) + "/" + await s.verify("HMAC", hmac,
     sig, enc.encode("Hi There!")) + "/" + await s.verify(
     "HMAC", hmac, new Uint8Array(10), enc.encode("Hi There")));
   var hmac1 = await s.importKey("raw", new Uint8Array(20).fill(0x0b),
     {name:"HMAC", hash:"SHA-1"}, true, ["sign","verify"]);
   out.push("hmacSha1:" + hex(await s.sign("HMAC", hmac1,
     enc.encode("Hi There"))));
   var ikm = await s.importKey("raw", new Uint8Array(22).fill(0x0b),
     "HKDF", false, ["deriveBits","deriveKey"]);
   out.push("hkdfInfo:" + keyInfo(ikm));
   out.push("hkdfRfc5869:" + hex(await s.deriveBits(
     {name:"HKDF", hash:"SHA-256",
      salt:unhex("000102030405060708090a0b0c"),
      info:unhex("f0f1f2f3f4f5f6f7f8f9")}, ikm, 336)));
   var pw = await s.importKey("raw", enc.encode("password"),
     "PBKDF2", false, ["deriveBits","deriveKey"]);
   out.push("pbkdf2:" + hex(await s.deriveBits(
     {name:"PBKDF2", hash:"SHA-256", salt:enc.encode("salt"),
      iterations:1}, pw, 256)));
   out.push("pbkdf2Sha1:" + hex(await s.deriveBits(
     {name:"PBKDF2", hash:"SHA-1", salt:enc.encode("salt"),
      iterations:4096}, pw, 160)));
   var derived = await s.deriveKey(
     {name:"HKDF", hash:"SHA-256", salt:new Uint8Array(0),
      info:enc.encode("info")}, ikm,
     {name:"AES-GCM", length:256}, true, ["encrypt","decrypt"]);
   out.push("deriveKeyAes:" + keyInfo(derived) + "/" +
     hex(await s.exportKey("raw", derived)).length);
   var derivedHmac = await s.deriveKey(
     {name:"PBKDF2", hash:"SHA-384", salt:enc.encode("s"),
      iterations:10}, pw,
     {name:"HMAC", hash:"SHA-384"}, true, ["sign"]);
   out.push("deriveKeyHmac:" + keyInfo(derivedHmac));
   out.push("deriveErrors:" + await att(s.deriveBits(
       {name:"HKDF", hash:"SHA-256", salt:new Uint8Array(0),
        info:new Uint8Array(0)}, ikm, null)) +
     "/" + await att(s.deriveBits(
       {name:"HKDF", hash:"SHA-256", salt:new Uint8Array(0),
        info:new Uint8Array(0)}, ikm, 12)) +
     "/" + await att(s.deriveBits(
       {name:"PBKDF2", hash:"SHA-256", salt:enc.encode("s"),
        iterations:0}, pw, 128)) +
     "/" + await att(s.exportKey("raw", ikm)) +
     "/" + await att(s.exportKey("jwk", pw)) +
     "/" + await att(s.importKey("raw", enc.encode("x"),
       "HKDF", true, ["deriveBits"])));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "ecdsa-vectors",
        r##"
 (async function () {
   var s = crypto.subtle;
   var curves = ["P-256", "P-384", "P-521"];
   for (var i = 0; i < curves.length; i++) {
     var curve = curves[i], vec = V[curve];
     var priv = await s.importKey("jwk", vec.jwkPriv,
       {name:"ECDSA", namedCurve:curve}, true, ["sign"]);
     var pub = await s.importKey("jwk", vec.jwkPub,
       {name:"ECDSA", namedCurve:curve}, true, ["verify"]);
     out.push(curve + "Info:" + keyInfo(priv) + ";" + keyInfo(pub));
     out.push(curve + "Verify:" + await s.verify(
       {name:"ECDSA", hash:vec.hash}, pub, unhex(vec.sig),
       enc.encode("abc")) + "/" + await s.verify(
       {name:"ECDSA", hash:vec.hash}, pub, unhex(vec.sig),
       enc.encode("abd")));
     var sig = await s.sign({name:"ECDSA", hash:vec.hash},
       priv, enc.encode("abc"));
     out.push(curve + "Sign:" + sig.byteLength + "/" +
       await s.verify({name:"ECDSA", hash:vec.hash}, pub, sig,
         enc.encode("abc")));
     out.push(curve + "Export:" +
       hex(await s.exportKey("spki", pub)) + ";" +
       hex(await s.exportKey("pkcs8", priv)) + ";" +
       hex(await s.exportKey("raw", pub)));
     out.push(curve + "Jwk:" +
       jwkInfo(await s.exportKey("jwk", pub)) + ";" +
       jwkInfo(await s.exportKey("jwk", priv)));
     var pubSpki = await s.importKey("spki", unhex(vec.spki),
       {name:"ECDSA", namedCurve:curve}, true, ["verify"]);
     var privPkcs8 = await s.importKey("pkcs8", unhex(vec.pkcs8),
       {name:"ECDSA", namedCurve:curve}, true, ["sign"]);
     var pubRaw = await s.importKey("raw", unhex(vec.raw),
       {name:"ECDSA", namedCurve:curve}, true, ["verify"]);
     out.push(curve + "ImportFormats:" + keyInfo(pubSpki) + ";" +
       keyInfo(privPkcs8) + ";" + keyInfo(pubRaw) + ";" +
       await s.verify({name:"ECDSA", hash:vec.hash}, pubRaw,
         unhex(vec.sig), enc.encode("abc")));
   }
   var vec256 = V["P-256"];
   out.push("ecErrors:" + await att(s.importKey("spki",
       unhex(vec256.spki), {name:"ECDSA", namedCurve:"P-384"},
       true, ["verify"])) +
     "/" + await att(s.importKey("raw", new Uint8Array(65),
       {name:"ECDSA", namedCurve:"P-256"}, true, ["verify"])) +
     "/" + await att(s.importKey("raw", unhex(vec256.raw),
       {name:"ECDSA", namedCurve:"P-256"}, true, ["sign"])) +
     "/" + await att(s.sign({name:"ECDSA"}, await s.importKey(
       "jwk", vec256.jwkPriv, {name:"ECDSA", namedCurve:"P-256"},
       true, ["sign"]), enc.encode("x"))) +
     "/" + await att(s.generateKey(
       {name:"ECDSA", namedCurve:"P-224"}, true, ["sign"])));
   var priv256 = await s.importKey("jwk", vec256.jwkPriv,
     {name:"ECDSA", namedCurve:"P-256"}, true, ["sign"]);
   out.push("ecExportErrors:" +
     await att(s.exportKey("raw", priv256)) + "/" +
     await att(s.exportKey("spki", priv256)));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "ecdh-x25519",
        r##"
 (async function () {
   var s = crypto.subtle;
   var curves = ["P-256", "P-384", "P-521"];
   for (var i = 0; i < curves.length; i++) {
     var curve = curves[i], vec = V[curve].ecdh;
     var priv = await s.importKey("jwk", vec.priv1,
       {name:"ECDH", namedCurve:curve}, true,
       ["deriveBits","deriveKey"]);
     var pub = await s.importKey("jwk", vec.pub2,
       {name:"ECDH", namedCurve:curve}, true, []);
     out.push(curve + "Ecdh:" + keyInfo(priv) + ";" +
       keyInfo(pub) + ";" + hex(await s.deriveBits(
         {name:"ECDH", public:pub}, priv, null)));
     out.push(curve + "EcdhTrunc:" + hex(await s.deriveBits(
       {name:"ECDH", public:pub}, priv, 128)));
   }
   var priv256 = await s.importKey("jwk", V["P-256"].ecdh.priv1,
     {name:"ECDH", namedCurve:"P-256"}, true, ["deriveBits","deriveKey"]);
   var pub256 = await s.importKey("jwk", V["P-256"].ecdh.pub2,
     {name:"ECDH", namedCurve:"P-256"}, true, []);
   var derived = await s.deriveKey(
     {name:"ECDH", public:pub256}, priv256,
     {name:"AES-GCM", length:128}, true, ["encrypt","decrypt"]);
   var ct = await s.encrypt({name:"AES-GCM", iv:new Uint8Array(12)},
     derived, enc.encode("secret"));
   out.push("ecdhDeriveKey:" + keyInfo(derived) + "/" +
     new TextDecoder().decode(await s.decrypt(
       {name:"AES-GCM", iv:new Uint8Array(12)}, derived, ct)));
   out.push("ecdhErrors:" + await att(s.deriveBits(
       {name:"ECDH", public:pub256}, priv256, 264)) +
     "/" + await att(s.deriveBits(
       {name:"ECDH", public:pub256}, priv256, 12)) +
     "/" + await att(s.deriveBits({name:"ECDH"}, priv256, null)));
   var xpriv = await s.importKey("jwk", V.x.jwkPriv,
     "X25519", true, ["deriveBits","deriveKey"]);
   var xpub = await s.importKey("jwk", V.x.pub2, "X25519", true, []);
   out.push("x25519:" + keyInfo(xpriv) + ";" + keyInfo(xpub) +
     ";" + hex(await s.deriveBits(
       {name:"X25519", public:xpub}, xpriv, null)));
   var xown = await s.importKey("spki", unhex(V.x.spki),
     "X25519", true, []);
   var xpriv8 = await s.importKey("pkcs8", unhex(V.x.pkcs8),
     "X25519", true, ["deriveBits"]);
   var xraw = await s.importKey("raw", unhex(V.x.raw),
     "X25519", true, []);
   out.push("x25519Formats:" + keyInfo(xown) + ";" +
     keyInfo(xpriv8) + ";" + keyInfo(xraw) + ";" +
     hex(await s.exportKey("spki", xown)) + ";" +
     hex(await s.exportKey("pkcs8", xpriv8)) + ";" +
     hex(await s.exportKey("raw", xraw)) + ";" +
     jwkInfo(await s.exportKey("jwk", xpriv)));
   var lowOrder = await s.importKey("raw", new Uint8Array(32),
     "X25519", true, []);
   out.push("x25519LowOrder:" + await att(s.deriveBits(
     {name:"X25519", public:lowOrder}, xpriv, null)));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "rsa-vectors",
        r##"
 (async function () {
   var s = crypto.subtle;
   var pub = await s.importKey("spki", unhex(V.rsa.spki),
     {name:"RSA-OAEP", hash:"SHA-256"}, true, ["encrypt","wrapKey"]);
   var priv = await s.importKey("pkcs8", unhex(V.rsa.pkcs8),
     {name:"RSA-OAEP", hash:"SHA-256"}, true, ["decrypt","unwrapKey"]);
   out.push("rsaInfo:" + keyInfo(pub) + ";" + keyInfo(priv));
   out.push("rsaOaepDecrypt:" + new TextDecoder().decode(
     await s.decrypt({name:"RSA-OAEP", label:enc.encode("lbl")},
       priv, unhex(V.rsa.oaepCt))));
   var ct = await s.encrypt({name:"RSA-OAEP"}, pub,
     enc.encode("roundtrip"));
   out.push("rsaOaepRoundtrip:" + ct.byteLength + "/" +
     new TextDecoder().decode(await s.decrypt(
       {name:"RSA-OAEP"}, priv, ct)));
   out.push("rsaOaepLabelError:" + await att(s.decrypt(
     {name:"RSA-OAEP", label:enc.encode("other")}, priv,
     unhex(V.rsa.oaepCt))));
   out.push("rsaExport:" + hex(await s.exportKey("spki", pub)) +
     ";" + hex(await s.exportKey("pkcs8", priv)));
   out.push("rsaJwk:" + jwkInfo(await s.exportKey("jwk", pub)) +
     ";" + jwkInfo(await s.exportKey("jwk", priv)));
   var jwkPub = await s.importKey("jwk", V.rsa.jwkPub,
     {name:"RSA-OAEP", hash:"SHA-256"}, true, ["encrypt"]);
   var jwkPriv = await s.importKey("jwk", V.rsa.jwkPriv,
     {name:"RSA-OAEP", hash:"SHA-256"}, true, ["decrypt"]);
   out.push("rsaJwkImport:" + keyInfo(jwkPub) + ";" +
     keyInfo(jwkPriv) + ";" + new TextDecoder().decode(
       await s.decrypt({name:"RSA-OAEP", label:enc.encode("lbl")},
         jwkPriv, unhex(V.rsa.oaepCt))));
   var pssPub = await s.importKey("spki", unhex(V.rsa.spki),
     {name:"RSA-PSS", hash:"SHA-256"}, true, ["verify"]);
   var pssPriv = await s.importKey("pkcs8", unhex(V.rsa.pkcs8),
     {name:"RSA-PSS", hash:"SHA-256"}, true, ["sign"]);
   out.push("rsaPssVerify:" + await s.verify(
     {name:"RSA-PSS", saltLength:32}, pssPub, unhex(V.rsa.pssSig),
     enc.encode("abc")) + "/" + await s.verify(
     {name:"RSA-PSS", saltLength:32}, pssPub, unhex(V.rsa.pssSig),
     enc.encode("abd")) + "/" + await s.verify(
     {name:"RSA-PSS", saltLength:16}, pssPub, unhex(V.rsa.pssSig),
     enc.encode("abc")));
   var pssSig = await s.sign({name:"RSA-PSS", saltLength:0},
     pssPriv, enc.encode("abc"));
   out.push("rsaPssSign:" + pssSig.byteLength + "/" +
     await s.verify({name:"RSA-PSS", saltLength:0}, pssPub,
       pssSig, enc.encode("abc")));
   var rsPub = await s.importKey("spki", unhex(V.rsa.spki),
     {name:"RSASSA-PKCS1-v1_5", hash:"SHA-256"}, true, ["verify"]);
   var rsPriv = await s.importKey("pkcs8", unhex(V.rsa.pkcs8),
     {name:"RSASSA-PKCS1-v1_5", hash:"SHA-256"}, true, ["sign"]);
   out.push("rsaRsassa:" + keyInfo(rsPriv) + ";" +
     hex(await s.sign("RSASSA-PKCS1-v1_5", rsPriv,
       enc.encode("abc"))) + ";" + await s.verify(
       "RSASSA-PKCS1-v1_5", rsPub, unhex(V.rsa.rsSig),
       enc.encode("abc")));
   out.push("rsaErrors:" + await att(s.exportKey("raw", pub)) +
     "/" + await att(s.importKey("raw", unhex(V.rsa.spki),
       {name:"RSA-OAEP", hash:"SHA-256"}, true, ["encrypt"])) +
     "/" + await att(s.sign({name:"RSA-PSS"}, pssPriv,
       enc.encode("x"))) +
     "/" + await att(s.encrypt({name:"RSA-OAEP"}, priv,
       enc.encode("x"))));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "ed25519-vectors",
        r##"
 (async function () {
   var s = crypto.subtle;
   var priv = await s.importKey("jwk", V.ed.jwkPriv,
     "Ed25519", true, ["sign"]);
   var pub = await s.importKey("jwk", V.ed.jwkPub,
     "Ed25519", true, ["verify"]);
   out.push("edInfo:" + keyInfo(priv) + ";" + keyInfo(pub));
   out.push("edSign:" + hex(await s.sign("Ed25519", priv,
     enc.encode("abc"))));
   out.push("edVerify:" + await s.verify("Ed25519", pub,
     unhex(V.ed.sig), enc.encode("abc")) + "/" +
     await s.verify("Ed25519", pub, unhex(V.ed.sig),
       enc.encode("abd")) + "/" + await s.verify("Ed25519",
       pub, new Uint8Array(10), enc.encode("abc")));
   out.push("edExport:" + hex(await s.exportKey("spki", pub)) +
     ";" + hex(await s.exportKey("pkcs8", priv)) + ";" +
     hex(await s.exportKey("raw", pub)) + ";" +
     jwkInfo(await s.exportKey("jwk", priv)));
   var pubSpki = await s.importKey("spki", unhex(V.ed.spki),
     "Ed25519", true, ["verify"]);
   var privPkcs8 = await s.importKey("pkcs8", unhex(V.ed.pkcs8),
     "Ed25519", true, ["sign"]);
   var pubRaw = await s.importKey("raw", unhex(V.ed.raw),
     "Ed25519", true, ["verify"]);
   out.push("edFormats:" + keyInfo(pubSpki) + ";" +
     keyInfo(privPkcs8) + ";" + keyInfo(pubRaw) + ";" +
     hex(await s.sign("Ed25519", privPkcs8, enc.encode("abc"))));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "generate-shape",
        r##"
 (async function () {
   var s = crypto.subtle;
   var aes = await s.generateKey({name:"AES-CTR", length:192},
     false, ["encrypt","wrapKey"]);
   out.push("genAes:" + keyInfo(aes) + "/" +
     (aes instanceof CryptoKey) + "/" +
     Object.getOwnPropertyNames(aes).join(",") + "/" +
     Object.prototype.toString.call(aes));
   var hmac = await s.generateKey({name:"HMAC", hash:"SHA-384"},
     true, ["sign","verify"]);
   out.push("genHmac:" + keyInfo(hmac));
   var ec = await s.generateKey({name:"ECDSA", namedCurve:"P-384"},
     false, ["sign","verify"]);
   out.push("genEc:" + Object.getOwnPropertyNames(ec).join(",") +
     ";" + keyInfo(ec.publicKey) + ";" + keyInfo(ec.privateKey) +
     ";" + (ec.publicKey instanceof CryptoKey));
   var ecdh = await s.generateKey({name:"ECDH", namedCurve:"P-256"},
     true, ["deriveBits"]);
   out.push("genEcdh:" + keyInfo(ecdh.publicKey) + ";" +
     keyInfo(ecdh.privateKey));
   var rsa = await s.generateKey(
     {name:"RSA-PSS", modulusLength:1024,
      publicExponent:new Uint8Array([1,0,1]), hash:"SHA-256"},
     true, ["sign","verify"]);
   out.push("genRsa:" + keyInfo(rsa.publicKey) + ";" +
     keyInfo(rsa.privateKey));
   var ed = await s.generateKey("Ed25519", true, ["sign","verify"]);
   var x = await s.generateKey("X25519", true, ["deriveKey"]);
   out.push("genOkp:" + keyInfo(ed.publicKey) + ";" +
     keyInfo(ed.privateKey) + ";" + keyInfo(x.publicKey) +
     ";" + keyInfo(x.privateKey));
   out.push("genErrors:" + await att(s.generateKey(
       {name:"AES-GCM", length:129}, true, ["encrypt"])) +
     "/" + await att(s.generateKey({name:"AES-GCM"}, true,
       ["encrypt"])) +
     "/" + await att(s.generateKey({name:"HMAC"}, true, ["sign"])) +
     "/" + await att(s.generateKey("HKDF", true, ["deriveBits"])) +
     "/" + await att(s.generateKey("FOO", true, ["sign"])) +
     "/" + await att(s.generateKey({name:"AES-GCM", length:128},
       true, [])) +
     "/" + await att(s.generateKey({name:"AES-GCM", length:128},
       true, ["bogus"])) +
     "/" + await att(s.generateKey({name:"AES-GCM", length:128},
       true, ["sign"])) +
     "/" + await att(s.generateKey(
       {name:"ECDSA", namedCurve:"P-256"}, true, [])) +
     "/" + await att(s.generateKey(
       {name:"ECDSA", namedCurve:"P-256"}, true, ["verify"])) +
     "/" + await att(s.generateKey(
       {name:"RSA-OAEP", modulusLength:256,
        publicExponent:new Uint8Array([1,0,1]), hash:"SHA-256"},
       true, ["encrypt","decrypt"])) +
     "/" + await att(s.generateKey(
       {name:"RSA-OAEP", modulusLength:1024,
        publicExponent:new Uint8Array([2]), hash:"SHA-256"},
       true, ["encrypt","decrypt"])));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "wrap-unwrap",
        r##"
 (async function () {
   var s = crypto.subtle;
   var wrapping = await s.importKey("raw",
     unhex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"),
     {name:"AES-GCM"}, true, ["wrapKey","unwrapKey"]);
   var key = await s.importKey("raw",
     unhex("00112233445566778899aabbccddeeff"), {name:"AES-CBC"},
     true, ["encrypt","decrypt"]);
   var wrapped = await s.wrapKey("raw", key, wrapping,
     {name:"AES-GCM", iv:new Uint8Array(12)});
   out.push("wrapGcm:" + hex(wrapped));
   var unwrapped = await s.unwrapKey("raw", wrapped, wrapping,
     {name:"AES-GCM", iv:new Uint8Array(12)},
     {name:"AES-CBC"}, true, ["encrypt","decrypt"]);
   out.push("unwrapGcm:" + hex(await s.exportKey("raw", unwrapped)));
   var wrappedJwk = await s.wrapKey("jwk", key, wrapping,
     {name:"AES-GCM", iv:new Uint8Array(12).fill(1)});
   var unwrappedJwk = await s.unwrapKey("jwk", wrappedJwk,
     wrapping, {name:"AES-GCM", iv:new Uint8Array(12).fill(1)},
     {name:"AES-CBC"}, true, ["encrypt","decrypt"]);
   out.push("wrapJwk:" + hex(await s.exportKey("raw", unwrappedJwk)) +
     "/" + keyInfo(unwrappedJwk));
   var kw = await s.importKey("raw",
     unhex("000102030405060708090a0b0c0d0e0f"), {name:"AES-KW"},
     true, ["wrapKey","unwrapKey"]);
   var hmac = await s.importKey("raw",
     unhex("00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"),
     {name:"HMAC", hash:"SHA-256"}, true, ["sign","verify"]);
   var wrappedKw = await s.wrapKey("raw", hmac, kw, "AES-KW");
   var unwrappedKw = await s.unwrapKey("raw", wrappedKw, kw,
     "AES-KW", {name:"HMAC", hash:"SHA-256"}, true, ["sign"]);
   out.push("wrapKw:" + hex(wrappedKw) + "/" +
     hex(await s.sign("HMAC", unwrappedKw, enc.encode("Hi There"))));
   var rsaPub = await s.importKey("spki", unhex(V.rsa.spki),
     {name:"RSA-OAEP", hash:"SHA-256"}, true, ["wrapKey"]);
   var rsaPriv = await s.importKey("pkcs8", unhex(V.rsa.pkcs8),
     {name:"RSA-OAEP", hash:"SHA-256"}, true, ["unwrapKey"]);
   var wrappedRsa = await s.wrapKey("raw", key, rsaPub,
     {name:"RSA-OAEP"});
   var unwrappedRsa = await s.unwrapKey("raw", wrappedRsa,
     rsaPriv, {name:"RSA-OAEP"}, {name:"AES-CBC"}, true,
     ["encrypt"]);
   out.push("wrapRsa:" + wrappedRsa.byteLength + "/" +
     hex(await s.exportKey("raw", unwrappedRsa)));
   var ecPriv = await s.importKey("jwk", V["P-256"].jwkPriv,
     {name:"ECDSA", namedCurve:"P-256"}, true, ["sign"]);
   var wrappedEc = await s.wrapKey("pkcs8", ecPriv, wrapping,
     {name:"AES-GCM", iv:new Uint8Array(12).fill(2)});
   var unwrappedEc = await s.unwrapKey("pkcs8", wrappedEc,
     wrapping, {name:"AES-GCM", iv:new Uint8Array(12).fill(2)},
     {name:"ECDSA", namedCurve:"P-256"}, true, ["sign"]);
   out.push("wrapEc:" + keyInfo(unwrappedEc) + "/" +
     hex(await s.exportKey("pkcs8", unwrappedEc)));
   var nonExtractable = await s.importKey("raw",
     new Uint8Array(16), {name:"AES-GCM"}, false, ["encrypt"]);
   var noWrapUsage = await s.importKey("raw",
     new Uint8Array(32), {name:"AES-GCM"}, true, ["encrypt"]);
   out.push("wrapErrors:" + await att(s.wrapKey("raw",
       nonExtractable, wrapping,
       {name:"AES-GCM", iv:new Uint8Array(12)})) +
     "/" + await att(s.wrapKey("raw", key, noWrapUsage,
       {name:"AES-GCM", iv:new Uint8Array(12)})) +
     "/" + await att(s.unwrapKey("raw", wrapped, wrapping,
       {name:"AES-GCM", iv:new Uint8Array(12).fill(9)},
       {name:"AES-CBC"}, true, ["encrypt"])) +
     "/" + await att(s.wrapKey("bogus", key, wrapping,
       {name:"AES-GCM", iv:new Uint8Array(12)})));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
    (
        "import-export-errors",
        r##"
 (async function () {
   var s = crypto.subtle;
   var aes = await s.importKey("raw", new Uint8Array(16),
     {name:"AES-GCM"}, false, ["encrypt"]);
   out.push("errors:" + await att(s.exportKey("raw", aes)) +
     "/" + await att(s.exportKey("spki", aes)) +
     "/" + await att(s.exportKey("bogus", aes)) +
     "/" + await att(s.importKey("bogus", new Uint8Array(16),
       {name:"AES-GCM"}, true, ["encrypt"])) +
     "/" + await att(s.importKey("spki", new Uint8Array(16),
       {name:"AES-GCM"}, true, ["encrypt"])) +
     "/" + await att(s.importKey("raw", new Uint8Array(15),
       {name:"AES-GCM"}, true, ["encrypt"])) +
     "/" + await att(s.encrypt(
       {name:"AES-CBC", iv:new Uint8Array(16)}, aes,
       enc.encode("x"))) +
     "/" + await att(s.decrypt(
       {name:"AES-GCM", iv:new Uint8Array(12)}, aes,
       enc.encode("x"))) +
     "/" + await att(s.encrypt(
       {name:"AES-GCM", iv:new Uint8Array(12)}, {},
       enc.encode("x"))));
   var jwk = {kty:"oct", k:"AAECAwQFBgcICQoLDA0ODw",
     alg:"A128GCM", ext:true, key_ops:["encrypt"]};
   var fromJwk = await s.importKey("jwk", jwk, {name:"AES-GCM"},
     true, ["encrypt"]);
   out.push("jwkOct:" + keyInfo(fromJwk) + "/" +
     hex(await s.exportKey("raw", fromJwk)) + "/" +
     jwkInfo(await s.exportKey("jwk", fromJwk)));
   out.push("jwkErrors:" + await att(s.importKey("jwk",
       {kty:"oct", k:"AAECAwQFBgcICQoLDA0ODw", alg:"A256GCM"},
       {name:"AES-GCM"}, true, ["encrypt"])) +
     "/" + await att(s.importKey("jwk",
       {kty:"oct", k:"AAECAwQFBgcICQoLDA0ODw", ext:false},
       {name:"AES-GCM"}, true, ["encrypt"])) +
     "/" + await att(s.importKey("jwk",
       {kty:"oct", k:"AAECAwQFBgcICQoLDA0ODw",
        key_ops:["decrypt"]},
       {name:"AES-GCM"}, true, ["encrypt"])) +
     "/" + await att(s.importKey("jwk",
       {kty:"EC", crv:"P-256", x:"AA", y:"AA"},
       {name:"AES-GCM"}, true, ["encrypt"])) +
     "/" + await att(s.importKey("jwk", "nope",
       {name:"AES-GCM"}, true, ["encrypt"])));
   var frozen = await s.generateKey({name:"AES-GCM", length:128},
     true, ["encrypt"]);
   out.push("frozen:" + Object.isFrozen(frozen.algorithm) + "/" +
     Object.isFrozen(frozen.usages) + "/" +
     (frozen.algorithm === frozen.algorithm) + "/" +
     (frozen.usages === frozen.usages));
 })().catch(function (e) { out.push("err:" + e.name + ":" + e.message); });
"##,
    ),
];

const WORKER_SCRIPT: &str = r##"
onmessage = function (e) {
  var out = [];
  out.push("Crypto=" + typeof Crypto);
  out.push("SubtleCrypto=" + typeof SubtleCrypto);
  out.push("CryptoKey=" + typeof CryptoKey);
  out.push("subtle=" + typeof crypto.subtle);
  out.push("digest=" + typeof crypto.subtle.digest);
  out.push("wrapKey=" + typeof crypto.subtle.wrapKey);
  var a = new Uint8Array(8);
  out.push("grv=" + (crypto.getRandomValues(a) === a));
  crypto.subtle.digest("SHA-256", new TextEncoder().encode("abc"))
    .then(function (buf) {
      var u = new Uint8Array(buf), hex = "";
      for (var i = 0; i < u.length; i++) {
        hex += (u[i] < 16 ? "0" : "") + u[i].toString(16);
      }
      out.push("sha256=" + hex);
      return crypto.subtle.generateKey(
        {name:"ECDSA", namedCurve:"P-256"}, true, ["sign","verify"]);
    })
    .then(function (pair) {
      out.push("pair=" + pair.publicKey.type + "/" +
        pair.privateKey.type + "/" +
        pair.privateKey.algorithm.namedCurve);
      postMessage(out.join("\n"));
    })
    .catch(function (err) {
      postMessage(out.join("\n") + "\nerr=" + err.name);
    });
};
"##;

fn worker_exe() {
    if std::env::var_os("PLUTO_TOK_WORKER_EXE").is_some() {
        return;
    }
    let current = std::env::current_exe().expect("current exe");
    let exe = current
        .ancestors()
        .find(|dir| {
            dir.file_name()
                .is_some_and(|name| name == "debug" || name == "release")
        })
        .map(|profile| profile.join("examples").join("tok_worker_host"))
        .expect("example path");
    assert!(
        exe.exists(),
        "tok_worker_host example not built at {}; run: \
         cargo build -p pluto-js --features tok-js --example tok_worker_host",
        exe.display()
    );
    // SAFETY: single-threaded test setup before any spawn.
    unsafe { std::env::set_var("PLUTO_TOK_WORKER_EXE", &exe) };
}

const WORKER_PAGE_SCRIPT: &str = r##"
globalThis.__r = 'pending'; globalThis.__err = '';
var w = new Worker('/w.js');
w.onmessage = function (e) {
  globalThis.__r = e.data; w.terminate();
};
w.onerror = function (e) {
  globalThis.__err = 'worker-error:' + e.message;
};
w.postMessage('go');
"##;

#[test]
fn crypto_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_SCRIPTS, 0);
    report("sync", DIFF_SCRIPTS.len(), &mismatches);
}

#[test]
fn crypto_async_differential() {
    let (_guard, mut realm) = realm();
    let mismatches = run_differential(&mut realm, DIFF_ASYNC_SCRIPTS, 1);
    report("async", DIFF_ASYNC_SCRIPTS.len(), &mismatches);
}

#[test]
fn crypto_worker_differential() {
    worker_exe();
    let (_guard, mut realm) = realm();
    let quick = {
        let mut tab = TabJs::new(&RealmConfig::default()).expect("quickjs tab");
        tab.set_dom_host(Box::new(diff_host()));
        tab.set_fetch_backend(std::sync::Arc::new(OriginBackend));
        let _ = tab.eval_script(WORKER_PAGE_SCRIPT, "diff.js");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        loop {
            let value = tab
                .eval_value("String(globalThis.__r)")
                .unwrap_or_else(|e| JsValue::String(format!("{e}")));
            if let JsValue::String(text) = &value {
                if text != "pending" {
                    break text.clone();
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "quick worker timed out"
            );
            let _ = tab.run_turn();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    tok_setup(&mut realm);
    let _ = realm.eval(EvalKind::Classic, WORKER_PAGE_SCRIPT, "diff.js");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    let tok = loop {
        let value = realm
            .eval_expr("String(globalThis.__r)")
            .unwrap_or_else(|e| JsValue::String(format!("{e}")));
        if let JsValue::String(text) = &value {
            if text != "pending" {
                break text.clone();
            }
        }
        assert!(std::time::Instant::now() < deadline, "tok worker timed out");
        let _ = realm.run_turn();
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    tok_teardown(&mut realm);
    assert_eq!(quick, tok, "worker differential");
    eprintln!("crypto worker: 1/1 identical");
}

#[test]
fn crypto_reset_restores_shape() {
    let (mut _guard, mut realm) = realm();
    tok_setup(&mut realm);
    let script = "typeof Crypto + '/' + typeof SubtleCrypto + \
        '/' + typeof CryptoKey + '/' + typeof crypto.subtle + \
        '/' + Object.getOwnPropertyNames(SubtleCrypto.prototype) \
            .join(',') + '/' + \
        (crypto.getRandomValues(new Uint8Array(4)).length)";
    let before = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    let _ = realm.reset();
    tok_setup(&mut realm);
    let after = realm
        .eval_expr(script)
        .unwrap_or_else(|e| JsValue::String(format!("{e}")));
    tok_teardown(&mut realm);
    assert_eq!(format!("{before:?}"), format!("{after:?}"));
    assert!(format!("{after:?}").contains("function/function/function/object"));
}
