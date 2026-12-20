//! Unit tests for the embedded QuickJS decipher module (synthetic player JS only).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

const SIG_JS: &str = r#"
var PLAYER = {
  sig: function(a) {
    a = a.split("");
    a.reverse();
    a.splice(0, 2);
    a.push("X");
    return a.join("");
  }
};
"#;

const N_JS: &str = r#"
var NF = function(a) {
  var b = a.split("");
  var c = [
    function(d, e) {
      e = (e % d.length + d.length) % d.length;
      for (var i = 0; i < e; i++) { d.push(d.shift()); }
    },
    function(d) { d.reverse(); }
  ];
  c[0](b, 2);
  c[1](b);
  return b.join("");
};
"#;

#[test]
fn extracts_signature_function_and_solves() {
    let solver = DecipherSolver::from_player_js(SIG_JS).expect("solver");
    assert!(solver.has_signature_solver());
    assert!(!solver.has_n_solver());
    // "abcdef" -> reverse "fedcba" -> splice(0,2) "dcba" -> push X -> "dcbaX"
    assert_eq!(solver.solve_signature("abcdef").unwrap(), "dcbaX");
    assert_eq!(solver.solve_signature("1234").unwrap(), "21X");
    assert!(matches!(
        solver.solve_n("abc"),
        Err(DecipherError::MissingNFunction)
    ));
}

#[test]
fn extracts_n_function_with_helper_array_and_solves() {
    let solver = DecipherSolver::from_player_js(N_JS).expect("solver");
    assert!(solver.has_n_solver());
    // "abcde" -> rotate left 2 "cdeab" -> reverse "baedc"
    assert_eq!(solver.solve_n("abcde").unwrap(), "baedc");
    assert_eq!(solver.solve_n("xy").unwrap(), "yx");
    assert!(matches!(
        solver.solve_signature("abc"),
        Err(DecipherError::MissingSignatureFunction)
    ));
}

#[test]
fn parses_signature_cipher_and_solves_both_params() {
    let combined = format!("{SIG_JS}\n{N_JS}");
    let solver = DecipherSolver::from_player_js(&combined).expect("solver");
    assert!(solver.has_signature_solver());
    assert!(solver.has_n_solver());

    let cipher = SignatureCipher::parse(
        "s=abcdef&sp=sig&url=https%3A%2F%2Frr1---sn-example.googlevideo.com%2Fvideoplayback%3Fexpire%3D123%26n%3Dabcde%26id%3Dxyz",
    )
    .expect("cipher");
    assert_eq!(cipher.s, "abcdef");
    assert_eq!(cipher.sp, "sig");
    assert_eq!(
        cipher.url,
        "https://rr1---sn-example.googlevideo.com/videoplayback?expire=123&n=abcde&id=xyz"
    );

    let url = solver.decipher_url(&cipher).expect("decipher");
    let parsed = url::Url::parse(&url).expect("valid url");
    let query: std::collections::HashMap<String, String> = parsed
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(query.get("sig").map(String::as_str), Some("dcbaX"));
    assert_eq!(query.get("n").map(String::as_str), Some("baedc"));
    assert_eq!(query.get("expire").map(String::as_str), Some("123"));
    assert_eq!(query.get("id").map(String::as_str), Some("xyz"));
}

#[test]
fn default_sp_is_signature_and_missing_n_is_a_noop() {
    let solver = DecipherSolver::from_player_js(SIG_JS).expect("solver");
    let cipher =
        SignatureCipher::parse("s=1234&url=https%3A%2F%2Fexample.com%2Fv%3Fa%3D1").expect("cipher");
    assert_eq!(cipher.sp, "signature");
    let url = solver.decipher_url(&cipher).expect("decipher");
    assert!(url.contains("a=1"));
    assert!(url.contains("signature=21X"));
    // No n parameter -> transform_url_n returns the URL unchanged.
    assert_eq!(
        solver.transform_url_n("https://example.com/v?x=1").unwrap(),
        "https://example.com/v?x=1"
    );
}

#[test]
fn rejects_invalid_cipher_payloads() {
    assert!(matches!(
        SignatureCipher::parse("url=https%3A%2F%2Fexample.com%2Fv"),
        Err(DecipherError::InvalidCipher(_))
    ));
    assert!(matches!(
        SignatureCipher::parse("s=abc"),
        Err(DecipherError::InvalidCipher(_))
    ));
    assert!(matches!(
        SignatureCipher::parse("s=abc&url=not-a-url"),
        Err(DecipherError::InvalidUrl(_))
    ));
}

#[test]
fn reports_missing_functions_and_oversized_input() {
    assert!(matches!(
        DecipherSolver::from_player_js("var x = 1;"),
        Err(DecipherError::MissingFunctions)
    ));
    let huge = "x".repeat(MAX_PLAYER_JS_BYTES + 1);
    assert!(matches!(
        DecipherSolver::from_player_js(&huge),
        Err(DecipherError::LimitExceeded(_))
    ));
}

#[test]
fn interrupts_infinite_loop_and_reports_limit_exceeded() {
    let js = r#"
var LOOP = function(a) {
  a = a.split("");
  while (true) {}
  return a.join("");
};
"#;
    let solver = DecipherSolver::from_player_js(js).expect("solver");
    let started = Instant::now();
    let err = solver
        .solve_signature("abc")
        .expect_err("infinite loop must be interrupted");
    assert!(
        matches!(err, DecipherError::LimitExceeded(_) | DecipherError::Js(_)),
        "unexpected error: {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "solver hung for {:?}",
        started.elapsed()
    );
}

#[test]
fn transform_url_n_and_into_url_preserve_existing_encoding() {
    let js = r#"
var N = function(a) {
  var b = [function(x) { return x.reverse(); }];
  a = a.split("");
  a = b[0](a);
  return a.join("");
};
"#;
    let solver = DecipherSolver::from_player_js(js).expect("solver");
    let raw =
        "https://rr1---sn-test.googlevideo.com/videoplayback?itag=18&sig=a%2Fb%3Dc&n=abc#frag";
    let transformed = solver.transform_url_n(raw).expect("transform");
    assert_eq!(
        transformed,
        "https://rr1---sn-test.googlevideo.com/videoplayback?itag=18&sig=a%2Fb%3Dc&n=cba#frag"
    );
    let cipher = SignatureCipher {
        s: "abc".to_string(),
        sp: "sig".to_string(),
        url: "https://rr1---sn-test.googlevideo.com/videoplayback?mime=video%2Fmp4#frag"
            .to_string(),
    };
    let out = cipher.into_url("x/y+z=").expect("into_url");
    assert_eq!(
        out,
        "https://rr1---sn-test.googlevideo.com/videoplayback?mime=video%2Fmp4&sig=x%2Fy%2Bz%3D#frag"
    );
}
