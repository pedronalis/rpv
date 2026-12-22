use crate::sha256::sha256;
use crate::{Error, Model, NN_BUDGET, Op, variant::Epi};
use serde_json::{Value, json};
use std::path::PathBuf;

// ---- tiny containers ----

const HEADER_END: usize = 1024;
const OFFSETS: [usize; 4] = [1024, 1536, 2048, 2560];

fn base_header() -> Value {
    let t = |name: &str, shape: Value, offset: usize, len: usize| json!({"name": name, "dtype": "f32", "shape": shape, "offset": offset, "len": len});
    json!({
        "ops": [
            {"op": "Conv2d", "in": ["x"], "out": "y1", "cin": 3, "cout": 4, "k": 3, "stride": 1, "pad": 1,
             "dilation": 1, "groups": 1, "weight": "w", "bias": "b"},
            {"op": "Act", "in": ["y1"], "out": "y2", "kind": "relu"},
            {"op": "Mul", "in": ["y2", "k"], "out": "y3"},
        ],
        "tensors": [
            t("w", json!([4, 3, 3, 3]), OFFSETS[0], 432), t("b", json!([4]), OFFSETS[1], 16),
            t("k", json!([4]), OFFSETS[2], 16), t("k1", json!([1]), OFFSETS[3], 4),
        ],
        "inputs": ["x"], "outputs": ["y3"], "train_manifest_sha256": "0", "scale": 1,
        "domain": "ycbcr444-coded", "crop_to_scale": true, "input_channels": 3,
    })
}

/// Serialise a header with the four tensors always stored at their base offsets.
fn build(h: &Value) -> Vec<u8> {
    let text = serde_json::to_vec(h).unwrap();
    assert!(text.len() <= HEADER_END - 12);
    let mut out = b"RPVNN\0\x01\0".to_vec();
    out.extend_from_slice(&((HEADER_END - 12) as u32).to_le_bytes());
    out.extend_from_slice(&text);
    out.resize(HEADER_END, b' ');
    for (off, n) in OFFSETS.iter().zip([108, 4, 4, 1]) {
        out.resize(*off, 0);
        for i in 0..n {
            out.extend_from_slice(&(0.01 * (i + 1) as f32).to_le_bytes());
        }
    }
    out
}

fn parse(bytes: &[u8]) -> crate::Result<Model> {
    Model::parse(bytes, &sha256(bytes))
}
fn reject_bytes(bytes: &[u8], fragment: &str) {
    match parse(bytes) {
        Err(Error::Invalid(m)) => assert!(m.contains(fragment), "message {m:?} lacks {fragment:?}"),
        Err(e) => panic!("wrong error {e:?}, wanted {fragment:?}"),
        Ok(_) => panic!("accepted a file that must be refused for {fragment:?}"),
    }
}
fn reject(fragment: &str, edit: impl FnOnce(&mut Value)) {
    let mut h = base_header();
    edit(&mut h);
    reject_bytes(&build(&h), fragment);
}

#[test]
fn sha256_known_answers() {
    let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
    assert_eq!(
        hex(sha256(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        hex(sha256(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let long = vec![b'a'; 1_000_000];
    assert_eq!(
        hex(sha256(&long)),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
}

#[test]
fn base_model_parses() {
    let m = parse(&build(&base_header())).unwrap();
    assert_eq!(m.nodes.len(), 3);
    assert_eq!(
        (m.scale(), m.crop_to_scale(), m.input_channels()),
        (1, true, 3)
    );
    assert!(matches!(
        m.nodes[0].op,
        Op::Conv2d {
            cin: 3,
            cout: 4,
            k: 3,
            ..
        }
    ));
    assert_eq!(m.consts[0].data[0], 0.01);
    assert_eq!(m.consts[0].data.len(), 108);
}

#[test]
fn optional_keys_default() {
    let mut h = base_header();
    h.as_object_mut().unwrap().remove("crop_to_scale");
    h.as_object_mut().unwrap().remove("input_channels");
    let m = parse(&build(&h)).unwrap();
    assert!(m.crop_to_scale() && m.input_channels() == 3);
}

#[test]
fn wrong_sha_is_refused_before_parsing() {
    let bytes = build(&base_header());
    let mut wrong = sha256(&bytes);
    wrong[31] ^= 1;
    assert!(matches!(
        Model::parse(&bytes, &wrong),
        Err(Error::Sha256Mismatch)
    ));
    // Garbage with a matching hash still reaches (and fails) the parser; garbage with a wrong hash never does.
    assert!(matches!(
        Model::parse(b"garbage", &[0; 32]),
        Err(Error::Sha256Mismatch)
    ));
    let mut flipped = bytes.clone();
    flipped[2000] ^= 1;
    assert!(matches!(
        Model::parse(&flipped, &sha256(&bytes)),
        Err(Error::Sha256Mismatch)
    ));
}

#[test]
fn container_rules() {
    let good = build(&base_header());
    let mut b = good.clone();
    b[0] = b'X';
    reject_bytes(&b, "magic");
    reject_bytes(&good[..11], "magic");
    let mut b = good.clone();
    b[8..12].copy_from_slice(&(good.len() as u32).to_le_bytes());
    reject_bytes(&b, "truncated header");
    let mut b = good.clone();
    b[12] = 0xff;
    reject_bytes(&b, "UTF-8");
    let mut b = good.clone();
    b[12..14].copy_from_slice(b"{{");
    reject_bytes(&b, "not JSON");
    let mut b = good.clone();
    b.push(0);
    reject_bytes(&b, "trailing");
}

#[test]
fn truncation_at_every_boundary() {
    let good = build(&base_header());
    let ends = [
        0,
        7,
        8,
        11,
        12,
        13,
        HEADER_END - 1,
        HEADER_END,
        HEADER_END + 1,
        1456,
        1536,
        1551,
        1552,
        2063,
        2064,
        2563,
    ];
    for n in ends {
        assert!(
            parse(&good[..n]).is_err(),
            "a file cut at {n} bytes was accepted"
        );
    }
    assert!(parse(&good).is_ok());
}

#[test]
fn header_rules() {
    for key in [
        "ops",
        "tensors",
        "inputs",
        "outputs",
        "train_manifest_sha256",
        "scale",
        "domain",
    ] {
        reject("missing", |h| {
            h.as_object_mut().unwrap().remove(key);
        });
    }
    reject("domain or scale", |h| h["domain"] = json!("rgb"));
    for bad in [
        json!(3),
        json!(0),
        json!(true),
        json!(1.0),
        json!("1"),
        json!(null),
    ] {
        reject("scale", |h| h["scale"] = bad);
    }
    reject("crop_to_scale", |h| h["crop_to_scale"] = json!(1));
    reject("input_channels", |h| h["input_channels"] = json!(0));
    reject("input_channels", |h| h["input_channels"] = json!(1.5));
    reject("exactly one", |h| h["inputs"] = json!(["x", "z"]));
    reject("exactly one", |h| h["inputs"] = json!([]));
    reject("exactly one", |h| h["outputs"] = json!(["y3", "y2"]));
    reject("exactly one", |h| h["outputs"] = json!([]));
}

#[test]
fn tensor_rules() {
    reject("dtype or length", |h| {
        h["tensors"][1]["dtype"] = json!("f16")
    });
    reject("dtype or length", |h| h["tensors"][1]["len"] = json!(20));
    reject("dtype or length", |h| h["tensors"][1]["shape"] = json!([5]));
    reject("multiple of", |h| h["tensors"][1]["offset"] = json!(1537));
    reject("overlaps", |h| h["tensors"][0]["offset"] = json!(512));
    reject("overlaps", |h| h["tensors"][1]["offset"] = json!(1280));
    reject("truncated", |h| h["tensors"][3]["offset"] = json!(4096));
    reject("duplicate", |h| h["tensors"][1]["name"] = json!("w"));
}

fn op(kind: &str, ins: &[&str], out: &str) -> Value {
    json!({"op": kind, "in": ins, "out": out})
}
fn conv(i: &str, o: &str, cin: u32, cout: u32, groups: u32, w: &str, b: Value) -> Value {
    json!({"op": "Conv2d", "in": [i], "out": o, "cin": cin, "cout": cout, "k": 3, "stride": 1, "pad": 1,
           "dilation": 1, "groups": groups, "weight": w, "bias": b})
}

#[test]
fn op_rules() {
    reject("unknown op", |h| h["ops"][1]["op"] = json!("Softmax"));
    reject("unknown kind", |h| h["ops"][1]["kind"] = json!("gelu"));
    reject("missing key kind", |h| {
        h["ops"][1].as_object_mut().unwrap().remove("kind");
    });
    for key in [
        "cin", "cout", "k", "stride", "pad", "dilation", "groups", "weight",
    ] {
        reject("missing key", |h| {
            h["ops"][0].as_object_mut().unwrap().remove(key);
        });
    }
    reject("missing key out", |h| {
        h["ops"][1].as_object_mut().unwrap().remove("out");
    });
    reject("missing key in", |h| {
        h["ops"][1].as_object_mut().unwrap().remove("in");
    });
    reject("weight shape", |h| h["ops"][0]["cout"] = json!(2));
    reject("weight shape", |h| h["ops"][0]["k"] = json!(1));
    reject("bias shape", |h| h["ops"][0]["bias"] = json!("k1"));
    reject("bias tensor", |h| h["ops"][0]["bias"] = json!("nope"));
    reject("bias is not", |h| h["ops"][0]["bias"] = json!(3));
    reject("weight tensor", |h| h["ops"][0]["weight"] = json!("nope"));
    reject("stride", |h| h["ops"][0]["stride"] = json!(0));
    reject("dilation", |h| h["ops"][0]["dilation"] = json!(0));
    reject("groups", |h| h["ops"][0]["groups"] = json!(0));
    reject("k out of range", |h| h["ops"][0]["k"] = json!(300));
    reject("wrong number", |h| h["ops"][1]["in"] = json!(["y1", "y1"]));
    reject("wrong number", |h| h["ops"][2]["in"] = json!(["y2"]));
    reject("wrong number", |h| h["ops"][0]["in"] = json!([]));
    reject(
        "r below",
        |h| h["ops"][1] = json!({"op": "PixelShuffle", "in": ["y1"], "out": "y2", "r": 0}),
    );
}

/// The base model plus a second convolution `z` (reads `x`, so its input is quantised).
fn int8_header(keys: Value) -> Value {
    let mut h = base_header();
    h["ops"]
        .as_array_mut()
        .unwrap()
        .insert(1, conv("x", "z", 3, 4, 1, "w", json!("b")));
    h["int8"] = keys;
    h
}

#[test]
fn int8_header_rules() {
    // No key: no int8 form, and nothing to check.
    let m = parse(&build(&base_header())).unwrap();
    assert!(!m.has_int8());
    // Keys are exposed per node; a key on the first convolution is allowed and unused.
    let m = parse(&build(&int8_header(json!({"z": 0.0625})))).unwrap();
    assert!(m.has_int8());
    assert_eq!((m.int8_scale(0), m.int8_scale(1)), (None, Some(0.0625)));
    assert_eq!(
        m.conv_roles(),
        [
            (0, super::ConvRole::FirstFloat),
            (1, super::ConvRole::Quantised)
        ]
    );
    let m = parse(&build(&int8_header(json!({"y1": 0.5, "z": 0.01})))).unwrap();
    assert_eq!(m.int8_scale(1), Some(0.01f32));
    // The three checks of FORMAT.md.
    let bad = |keys: Value, fragment: &str| reject_bytes(&build(&int8_header(keys)), fragment);
    bad(json!({}), "no int8 scale");
    bad(json!({"y1": 0.5}), "no int8 scale");
    bad(json!({"z": 0.5, "y2": 0.5}), "not the out of a Conv2d");
    bad(json!({"z": 0.5, "x": 0.5}), "not the out of a Conv2d");
    bad(json!({"z": 0.5, "nope": 0.5}), "not the out of a Conv2d");
    for scale in [
        json!(0),
        json!(-0.5),
        json!("0.01"),
        json!(1e-50),
        json!(1e50),
        json!(null),
    ] {
        bad(json!({"z": scale}), "int8 scale");
    }
    let mut h = int8_header(json!({"z": 0.5}));
    h["int8"] = json!([0.5]);
    reject_bytes(&build(&h), "not an object");
}

#[test]
fn name_rules() {
    reject("not unique", |h| h["ops"][1]["out"] = json!("y1"));
    reject("not unique", |h| h["ops"][1]["out"] = json!("w"));
    reject("not unique", |h| h["ops"][1]["out"] = json!("x"));
    reject("not defined", |h| h["ops"][1]["in"] = json!(["nope"]));
    reject("consumed", |h| h["ops"][1]["in"] = json!(["y3"]));
    reject("second operand", |h| h["ops"][1]["in"] = json!(["k"]));
    reject("second operand", |h| h["ops"][0]["in"] = json!(["w"]));
    reject("second operand", |h| h["ops"][2]["in"] = json!(["k", "y2"]));
    reject("second operand", |h| {
        h["ops"][1] = op("Concat", &["y1", "k"], "y2")
    });
    reject("consumed", |h| {
        h["ops"]
            .as_array_mut()
            .unwrap()
            .push(op("Act", &["y3"], "y4"))
    });
    reject("consumed", |h| h["outputs"] = json!(["x"]));
    reject("output is not produced", |h| h["outputs"] = json!(["zz"]));
    reject("also a tensor name", |h| {
        h["inputs"] = json!(["w"]);
        h["ops"][0]["in"] = json!(["w"]);
    });
}

#[test]
fn channel_rules() {
    reject("divisible by groups", |h| {
        h["ops"][0] = conv("x", "y1", 3, 4, 2, "w", json!("b"))
    });
    reject("divisible by groups", |h| {
        h["ops"][0] = conv("x", "y1", 3, 4, 3, "w", json!("b"))
    });
    reject("zero channels", |h| h["ops"][0]["cin"] = json!(0));
    reject("zero channels", |h| h["ops"][0]["cout"] = json!(0));
    reject("but the input has", |h| h["ops"][0]["cin"] = json!(4));
    reject("but the input has", |h| h["input_channels"] = json!(4));
    reject(
        "not divisible by r*r",
        |h| h["ops"][1] = json!({"op": "PixelShuffle", "in": ["y1"], "out": "y2", "r": 3}),
    );
    reject("constant must be", |h| {
        h["ops"][2]["in"] = json!(["y2", "w"])
    });
    reject("not defined", |h| h["ops"][2]["in"] = json!(["y2", "b2"]));
    reject("constant must be", |h| {
        h["ops"][2]["in"] = json!(["x", "k"])
    });
    reject("constant must be", |h| {
        h["input_channels"] = json!(3);
        h["ops"][2]["in"] = json!(["y2", "x"]);
    });
}

#[test]
fn accepted_shapes_of_valid_ops() {
    // A constant [1], activations with matching channels, Concat, groups: all valid and parse.
    let mut h = base_header();
    h["ops"][2]["in"] = json!(["y2", "k1"]);
    h["ops"]
        .as_array_mut()
        .unwrap()
        .push(op("Add", &["y3", "y2"], "y4"));
    h["ops"]
        .as_array_mut()
        .unwrap()
        .push(op("Concat", &["y4", "y3", "y2"], "y5"));
    h["ops"]
        .as_array_mut()
        .unwrap()
        .push(conv("y5", "y6", 12, 4, 4, "w", Value::Null));
    h["outputs"] = json!(["y6"]);
    let m = parse(&build(&h)).unwrap();
    assert_eq!(m.nodes.len(), 6);
    assert_eq!(m.plan([5, 4], NN_BUDGET).unwrap().shapes[6], [4, 4, 5]);
    h["ops"][5]["groups"] = json!(2);
    reject_bytes(&build(&h), "weight shape");
}

// ---- shapes and plan ----

fn model_with(f: impl FnOnce(&mut Value)) -> Model {
    let mut h = base_header();
    f(&mut h);
    parse(&build(&h)).unwrap()
}

#[test]
fn plan_of_the_base_model() {
    let m = parse(&build(&base_header())).unwrap();
    let p = m.plan([10, 6], NN_BUDGET).unwrap();
    assert_eq!(
        p.shapes,
        vec![[3, 6, 10], [4, 6, 10], [4, 6, 10], [4, 6, 10]]
    );
    assert_eq!(p.output_shape, [4, 6, 10]);
    // 60 pixels x 1 vec4 x 16 bytes; y2 reuses the input buffer; the output y3 has a
    // buffer of its own.
    assert_eq!(p.buffer_bytes, vec![960, 960, 960]);
    assert_eq!(p.buffer_of, vec![0, 1, 0, 2]);
    assert_eq!(p.total_bytes, 2880);
    // channels pad to a multiple of 4
    assert_eq!(
        super::plan::tensor_bytes([5, 2, 3]).unwrap(),
        2 * 3 * 2 * 16
    );
}

#[test]
fn plan_errors_are_not_panics() {
    let m = parse(&build(&base_header())).unwrap();
    assert!(matches!(m.plan([0, 5], NN_BUDGET), Err(Error::Invalid(_))));
    assert!(matches!(m.plan([5, 0], NN_BUDGET), Err(Error::Invalid(_))));
    assert!(matches!(
        m.plan([10, 6], 2879),
        Err(Error::TooLarge {
            needed: 2880,
            budget: 2879
        })
    ));
    assert!(m.plan([10, 6], 2880).is_ok());
    assert!(m.plan([u32::MAX, u32::MAX], NN_BUDGET).is_err());
    // 1x1 input through a 3x3 conv without padding
    let nopad = model_with(|h| h["ops"][0]["pad"] = json!(0));
    assert!(matches!(
        nopad.plan([2, 2], NN_BUDGET),
        Err(Error::Invalid(_))
    ));
    assert_eq!(nopad.plan([3, 3], NN_BUDGET).unwrap().shapes[1], [4, 1, 1]);
}

fn unshuffle_model(r: u64, scale: u64, crop: bool) -> Model {
    // input 3 -> unshuffle r -> 3 r^2 -> 1x1 conv to 4 r^2 ... reuse base weights through a 3x3 conv instead.
    let cin = 3 * r * r;
    let mut h = base_header();
    h["ops"] = json!([
        {"op": "PixelUnshuffle", "in": ["x"], "out": "u", "r": r},
        {"op": "PixelShuffle", "in": ["u"], "out": "v", "r": r},
    ]);
    h["outputs"] = json!(["v"]);
    h["scale"] = json!(scale);
    h["crop_to_scale"] = json!(crop);
    let _ = cin;
    parse(&build(&h)).unwrap()
}

#[test]
fn unshuffle_pads_and_crops() {
    let m = unshuffle_model(2, 1, true);
    let p = m.plan([5, 7], NN_BUDGET).unwrap();
    assert_eq!(p.shapes[1], [12, 4, 3]);
    assert_eq!(p.shapes[2], [3, 8, 6]);
    assert_eq!(p.output_shape, [3, 7, 5]);
    let uncropped = unshuffle_model(2, 1, false)
        .plan([5, 7], NN_BUDGET)
        .unwrap();
    assert_eq!(uncropped.output_shape, [3, 8, 6]);
    let by4 = unshuffle_model(4, 1, true).plan([9, 7], NN_BUDGET).unwrap();
    assert_eq!(by4.shapes[1], [48, 2, 3]);
    assert_eq!(by4.output_shape, [3, 7, 9]);
    // no padding needed: nothing changes; a pad as large as the dimension is the torch error
    assert_eq!(m.plan([4, 6], NN_BUDGET).unwrap().output_shape, [3, 6, 4]);
    assert!(matches!(m.plan([1, 6], NN_BUDGET), Err(Error::Invalid(_))));
    assert!(matches!(m.plan([4, 1], NN_BUDGET), Err(Error::Invalid(_))));
    assert!(unshuffle_model(4, 1, true).plan([1, 8], NN_BUDGET).is_err());
}

#[test]
fn add_and_concat_need_equal_spatial_sizes() {
    let m = model_with(|h| {
        h["ops"] = json!([
            conv("x", "y1", 3, 4, 1, "w", Value::Null),
            {"op": "Conv2d", "in": ["x"], "out": "y2", "cin": 3, "cout": 4, "k": 3, "stride": 2, "pad": 1,
             "dilation": 1, "groups": 1, "weight": "w", "bias": null},
            op("Add", &["y1", "y2"], "y3"),
        ]);
    });
    assert!(matches!(m.plan([8, 8], NN_BUDGET), Err(Error::Invalid(_))));
    let c = model_with(|h| {
        h["ops"] = json!([
            conv("x", "y1", 3, 4, 1, "w", Value::Null),
            {"op": "Conv2d", "in": ["x"], "out": "y2", "cin": 3, "cout": 4, "k": 3, "stride": 2, "pad": 1,
             "dilation": 1, "groups": 1, "weight": "w", "bias": null},
            op("Concat", &["y1", "y2"], "y3"),
        ]);
    });
    assert!(matches!(c.plan([8, 8], NN_BUDGET), Err(Error::Invalid(_))));
    assert_eq!(c.plan([1, 1], NN_BUDGET).unwrap().shapes[3], [8, 1, 1]);
}

/// No two values whose lifetimes overlap share a buffer, and every buffer is large enough.
fn assert_plan_sane(m: &Model, p: &super::plan::Layout) {
    let death = m.death_steps();
    let n = p.shapes.len();
    for (a, &death_a) in death.iter().enumerate() {
        assert!(p.buffer_bytes[p.buffer_of[a]] >= super::plan::tensor_bytes(p.shapes[a]).unwrap());
        for b in a + 1..n {
            if p.buffer_of[a] == p.buffer_of[b] {
                assert!(
                    death_a < b - 1,
                    "values {a} and {b} are live together in buffer {}",
                    p.buffer_of[a]
                );
            }
        }
    }
    assert_eq!(p.total_bytes, p.buffer_bytes.iter().sum::<u64>());
    // The model output owns its buffer: no other value, the input included, ever lives in it.
    let out = p.buffer_of[m.output];
    for (v, &b) in p.buffer_of.iter().enumerate() {
        assert!(
            v == m.output || b != out,
            "value {v} lives in the output buffer"
        );
    }
}

#[test]
fn base_plan_is_sane() {
    let m = parse(&build(&base_header())).unwrap();
    assert_plan_sane(&m, &m.plan([33, 17], NN_BUDGET).unwrap());
}

// ---- the lab's vectors (ignored: need `target/phase9/vectors`) ----

fn vectors_dir() -> PathBuf {
    let dir = std::env::var_os("RPV_NN_VECTORS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/phase9/vectors")
        });
    assert!(
        dir.join("index.json").is_file(),
        "no vectors at {}; generate them with: uv run --project lab/nn python lab/nn/vectors.py target/phase9/vectors",
        dir.display()
    );
    dir
}
fn index() -> (PathBuf, Value) {
    let dir = vectors_dir();
    let v = serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    (dir, v)
}
fn hex(d: [u8; 32]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}
fn dims(v: &Value) -> Vec<u32> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|d| d.as_u64().unwrap() as u32)
        .collect()
}

#[test]
#[ignore]
fn every_vector_parses_and_shapes_match() {
    let (dir, idx) = index();
    let vectors = idx["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 49);
    for v in vectors {
        let name = v["name"].as_str().unwrap();
        let bytes = std::fs::read(dir.join(v["model"].as_str().unwrap())).unwrap();
        assert_eq!(
            hex(sha256(&bytes)),
            v["model_sha256"].as_str().unwrap(),
            "{name}: sha256"
        );
        let m = parse(&bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let (i, o) = (dims(&v["input_shape"]), dims(&v["output_shape"]));
        assert_eq!(i[1], m.input_channels(), "{name}: input channels");
        let p = m
            .plan([i[3], i[2]], u64::MAX)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(p.output_shape.to_vec(), o[1..], "{name}: output shape");
        let len = std::fs::metadata(dir.join(v["output"].as_str().unwrap()))
            .unwrap()
            .len();
        let [c, h, w] = p.output_shape;
        assert_eq!(
            len,
            4 * u64::from(c) * u64::from(h) * u64::from(w),
            "{name}: output.f32 length"
        );
        assert_plan_sane(&m, &p);
        // The vectors that carry an int8 expectation are exactly the models with an int8 form, and each
        // quantised convolution has its scale.
        assert_eq!(m.has_int8(), v.get("output_int8").is_some(), "{name}: int8");
        if m.has_int8() {
            for (n, role) in m.conv_roles() {
                assert_eq!(
                    m.int8_scale(n).is_some(),
                    role == super::ConvRole::Quantised,
                    "{name}: node {n}"
                );
            }
        }
    }
}

#[test]
#[ignore]
fn every_reject_file_is_refused() {
    let (dir, idx) = index();
    let rejects = idx["reject"].as_array().unwrap();
    assert_eq!(rejects.len(), 21);
    for r in rejects {
        let name = r["name"].as_str().unwrap();
        let bytes = std::fs::read(dir.join(r["file"].as_str().unwrap())).unwrap();
        assert_eq!(
            hex(sha256(&bytes)),
            r["model_sha256"].as_str().unwrap(),
            "{name}: sha256"
        );
        match parse(&bytes) {
            Err(Error::Invalid(_)) => {}
            other => panic!("{name} ({}): {:?}", r["reason"], other.map(|_| "accepted")),
        }
    }
}

#[test]
#[ignore]
fn network_plans_fit_the_budget() {
    let (dir, idx) = index();
    let mut rows = Vec::new();
    for v in idx["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["kind"] == "network")
    {
        let name = v["name"].as_str().unwrap();
        if !name.ends_with("64x48") {
            continue;
        }
        let m = parse(&std::fs::read(dir.join(v["model"].as_str().unwrap())).unwrap()).unwrap();
        let at = |w, h| {
            let p = m.plan([w, h], u64::MAX).unwrap();
            assert_plan_sane(&m, &p);
            (p.total_bytes, p.buffer_bytes.len())
        };
        let (small, big) = (at(960, 540), at(1920, 1080));
        rows.push(format!(
            "{} 960x540 {} B ({} buffers)  1920x1080 {} B ({} buffers)",
            &name[..5],
            small.0,
            small.1,
            big.0,
            big.1
        ));
        assert!(
            small.0 < NN_BUDGET,
            "{name} at 960x540 is {} B, over the budget",
            small.0
        );
    }
    println!("{}", rows.join("\n"));
    assert_eq!(rows.len(), 5);
}

// ---- GPU executor, parts that need no GPU ----

#[path = "conv_source.rs"]
mod conv_source;

const CONV_SOURCE: &str = include_str!("shaders/conv.wgsl");

#[test]
fn same3_composition_handles_lf_and_crlf() {
    let lf = CONV_SOURCE.replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    let lf_shader = conv_source::same3(&lf);
    let crlf_shader = conv_source::same3(&crlf);
    assert_eq!(
        crlf_shader.replace("\r\n", "\n"),
        lf_shader.replace("\r\n", "\n")
    );
    assert!(lf_shader.contains("if write_same3_interior(id) { return; }"));
    let lf_group1 = conv_source::group1(&lf);
    let crlf_group1 = conv_source::group1(&crlf);
    assert_eq!(crlf_group1.replace("\r\n", "\n"), lf_group1);
    assert!(lf_group1.contains("let v = vec4<f32>(load(pix, ci));"));
}

const SHADER_SOURCES: [(&str, &str, &[u8]); 10] = [
    (
        "conv",
        include_str!("shaders/conv.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-conv.spv.z")),
    ),
    (
        "shuffle",
        include_str!("shaders/shuffle.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-shuffle.spv.z")),
    ),
    (
        "unshuffle",
        include_str!("shaders/unshuffle.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-unshuffle.spv.z")),
    ),
    (
        "elementwise",
        include_str!("shaders/elementwise.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-elementwise.spv.z")),
    ),
    (
        "concat",
        include_str!("shaders/concat.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-concat.spv.z")),
    ),
    (
        "quant",
        include_str!("shaders/quant.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-quant.spv.z")),
    ),
    (
        "concatq",
        include_str!("shaders/concatq.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-concatq.spv.z")),
    ),
    (
        "frame_in",
        include_str!("shaders/frame_in.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-frame_in.spv.z")),
    ),
    (
        "frame_out",
        include_str!("shaders/frame_out.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-frame_out.spv.z")),
    ),
    (
        "gate",
        include_str!("shaders/gate.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-gate.spv.z")),
    ),
];

#[test]
fn every_shader_compiles_and_its_spirv_validates() {
    let source = conv_source::same3(CONV_SOURCE);
    let single_group = conv_source::group1(CONV_SOURCE);
    let variants = [
        (
            "conv_same3",
            source.as_str(),
            &include_bytes!(concat!(env!("OUT_DIR"), "/nn-conv-same3.spv.z"))[..],
        ),
        (
            "conv_group1",
            single_group.as_str(),
            &include_bytes!(concat!(env!("OUT_DIR"), "/nn-conv-group1.spv.z"))[..],
        ),
    ];
    for (name, source, compressed) in SHADER_SOURCES.into_iter().chain(variants) {
        let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{name}: {e}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let words = crate::decode_spv(compressed).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let spv: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        // The Vulkan rules of the reference validator, when it is installed.
        if let Ok(mut child) = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&spv).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

#[test]
fn activation_layout_round_trips_on_odd_channel_counts() {
    for c in 1..=9u32 {
        let (h, w) = (3u32, 5u32);
        let data: Vec<f32> = (0..c * h * w).map(|i| i as f32 + 0.5).collect();
        let packed = super::pack::pack_quads(&data, [c, h, w]);
        assert_eq!(packed.len(), (h * w * c.div_ceil(4) * 4) as usize);
        assert_eq!(
            super::pack::unpack_quads(&packed, [c, h, w]),
            data,
            "c = {c}"
        );
        // Padding channels stay zero and every real value lands where the shaders index it.
        let q = c.div_ceil(4) as usize;
        for y in 0..h as usize {
            for x in 0..w as usize {
                for ch in 0..q * 4 {
                    let v = packed[((y * w as usize + x) * q + ch / 4) * 4 + ch % 4];
                    if ch >= c as usize {
                        assert_eq!(v, 0.0);
                    } else {
                        assert_eq!(v, data[(ch * h as usize + y) * w as usize + x]);
                    }
                }
            }
        }
    }
}

#[test]
fn conv_weight_repacking_is_a_bijection_with_zero_padding() {
    for (cout, cinpg, k) in [(5usize, 3usize, 3usize), (4, 4, 1), (1, 1, 5), (7, 2, 3)] {
        let w: Vec<f32> = (0..cout * cinpg * k * k).map(|i| i as f32 + 1.0).collect();
        let packed = super::pack::repack_conv(&w, cout, cinpg, k);
        let oq = cout.div_ceil(4);
        assert_eq!(packed.len(), k * k * cinpg * oq * 4);
        let mut back = vec![0.0; w.len()];
        let mut seen = 0;
        for tap in 0..k * k {
            for ci in 0..cinpg {
                for o in 0..oq * 4 {
                    let v = packed[((tap * cinpg + ci) * oq + o / 4) * 4 + o % 4];
                    if o >= cout {
                        assert_eq!(v, 0.0);
                    } else {
                        back[((o * cinpg + ci) * k + tap / k) * k + tap % k] = v;
                        seen += 1;
                    }
                }
            }
        }
        assert_eq!(seen, w.len());
        assert_eq!(back, w);
    }
}

#[test]
fn weight_blob_offsets_point_at_the_right_pieces() {
    let m = parse(&build(&base_header())).unwrap();
    let none = vec![false; m.nodes.len()];
    let none_u32 = vec![0u32; m.nodes.len()];
    let (blob, offsets) = super::pack::weight_blob(&m, false, &none, &none_u32).unwrap();
    assert_eq!(offsets.len(), m.nodes.len());
    for (n, off) in m.nodes.iter().zip(&offsets) {
        assert!(
            off.iter()
                .all(|&o| o % 4 == 0 && (o as usize) <= blob.len())
        );
        if let (
            super::Op::Conv2d {
                cin,
                cout,
                k,
                groups,
                ..
            },
            Some(w),
        ) = (&n.op, n.weight)
        {
            let packed = super::pack::repack_conv(
                &m.consts[w].data,
                *cout as usize,
                (cin / groups) as usize,
                usize::from(*k),
            );
            let got: Vec<f32> = blob[off[0] as usize..off[0] as usize + packed.len()]
                .iter()
                .map(|&b| f32::from_bits(b))
                .collect();
            assert_eq!(got, packed);
        }
    }
}

// ---- int8: quantiser, weights, packing, forms ----

#[test]
fn quantiser_rounds_half_to_even_and_clamps_at_127() {
    use super::quant::quantise;
    let q = |x: f32| quantise(x, 1.0);
    assert_eq!(
        [0.5, 1.5, 2.5, -0.5, -1.5, -2.5, 0.49, 0.51].map(q),
        [0, 2, 2, 0, -2, -2, 0, 1]
    );
    assert_eq!(
        [126.5, 127.0, 127.5, 300.0, -126.5, -127.0, -127.5, -300.0].map(q),
        [126, 127, 127, 127, -126, -127, -127, -127]
    );
    // The division is in float32 first: 3.0 / 2.0 = 1.5 -> 2, 5.0 / 2.0 = 2.5 -> 2.
    assert_eq!([quantise(3.0, 2.0), quantise(5.0, 2.0)], [2, 2]);
}

#[test]
fn weight_scales_are_per_output_channel() {
    use super::quant::{dequantised_weights, quantise_weights, weight_scales};
    // Two output channels of four weights: max |w| 127 gives scale 1; an all-zero channel gives scale 1.
    let w = [127.0, -63.5, 0.5, 1.5, 0.0, 0.0, 0.0, 0.0];
    assert_eq!(weight_scales(&w, 2), [1.0, 1.0]);
    let (q, s) = quantise_weights(&w, 2);
    assert_eq!(q, [127, -64, 0, 2, 0, 0, 0, 0]);
    assert_eq!(s, [1.0, 1.0]);
    // Channel scales differ: max 2.54 -> 0.02, max 0.127 -> 0.001; 1.27 / 0.02 = 63.5 -> 64.
    let w = [2.54, -1.27, 0.0, 0.01, 0.127, 0.0635, -0.001, 0.0];
    let s = weight_scales(&w, 2);
    assert_eq!(s, [2.54f32 / 127.0, 0.127f32 / 127.0]);
    let d = dequantised_weights(&w, 2);
    assert_eq!(d[0], 127.0 * s[0]);
    assert_eq!(d[2], 0.0);
    assert_eq!(d[7], 0.0);
    assert_eq!(d[6], -s[1]);
}

#[test]
fn int8_conv_weights_pack_four_input_channels_per_word() {
    use super::quant::{pack_int8_conv, pack4};
    assert_eq!(pack4([127, -127, 0, 1]), 0x0100_817f);
    // cout 2, cin 4, k 1: one word per output channel, the four input channels in the four bytes.
    let w: Vec<i8> = vec![1, 2, 3, 4, -1, -2, -3, -4];
    assert_eq!(
        pack_int8_conv(&w, 2, 4, 1),
        [0x0403_0201, 0xfcfd_feff, 0, 0]
    );
    // cout 1, cin 8, k 3: word (tap * 2 + input quad) * 4 + output, channel ci in byte ci % 4.
    let w: Vec<i8> = (0..8 * 9).map(|i| (i % 100) as i8 + 1).collect();
    let packed = pack_int8_conv(&w, 1, 8, 3);
    assert_eq!(packed.len(), 9 * 2 * 4);
    for tap in 0..9 {
        for ci in 0..8 {
            let word = packed[(tap * 2 + ci / 4) * 4];
            let byte = (word >> (8 * (ci % 4))) as u8 as i8;
            assert_eq!(byte, w[ci * 9 + tap], "tap {tap} channel {ci}");
        }
        for pad in 1..4 {
            assert_eq!(packed[(tap * 2) * 4 + pad], 0);
        }
    }
}

#[test]
fn only_a_model_with_the_int8_key_has_an_int8_form() {
    // `Plan::new` refuses `Precision::Int8` on a model without it (checked on the device by the tool).
    assert!(!parse(&build(&base_header())).unwrap().has_int8());
    let ops = json!([{"op": "Conv2d", "in": ["x"], "out": "y", "cin": 3, "cout": 16, "k": 3, "stride": 1,
        "pad": 1, "dilation": 1, "groups": 1, "weight": "w1", "bias": null}]);
    assert!(tiny_model(&ops, &json!({}), &[("w1", 3)]).has_int8());
}

/// Every object (a value in one form) has a buffer large enough, and objects that share a buffer are never
/// live together. Lifetimes are recomputed here from the nodes, independently of the planner.
fn assert_forms_sane(m: &Model, f: &super::int8::Forms, p: &super::plan::Layout) {
    let n = m.nodes.len();
    // (value, packed, birth, death)
    let mut objects = Vec::new();
    for v in 0..=n {
        let mut float_death = f.producer[v];
        let mut packed_death = f.producer[v];
        for (i, node) in m.nodes.iter().enumerate() {
            if f.skipped[i] || !node.inputs.contains(&super::Operand::Value(v)) {
                continue;
            }
            if f.variant[i] && !f.fin[i] {
                packed_death = packed_death.max(i);
            } else {
                float_death = float_death.max(i);
            }
        }
        // A folded attention tail reads its two sources at the step of its convolution, the last sum the input.
        for i in (0..n).filter(|&i| matches!(f.tail[i].epi, Epi::Attn | Epi::Add)) {
            if f.tail[i].sources.contains(&v) {
                float_death = float_death.max(i);
            }
        }
        for i in (0..n).filter(|&i| f.tail[i].epi == Epi::Shuffle2xAdd) {
            if f.tail[i].sources[0] == v {
                float_death = float_death.max(i);
            }
        }
        // A fused shuffle sum reads the two shuffles' inputs at its own step.
        for i in (0..n).filter(|&i| f.shuffle_add[i].is_some_and(|(x, _)| x.contains(&v))) {
            float_death = float_death.max(i);
        }
        if f.float[v] {
            let b = p.buffer_of[v];
            assert!(b != usize::MAX, "value {v}: float form has no buffer");
            assert!(
                p.buffer_bytes[b] >= super::plan::tensor_bytes(p.shapes[v]).unwrap(),
                "value {v}: float buffer too small"
            );
            let death = if v == m.output {
                usize::MAX
            } else {
                float_death
            };
            objects.push((v, false, f.producer[v], death));
        } else {
            assert_eq!(
                p.buffer_of[v],
                usize::MAX,
                "value {v}: float form not wanted"
            );
        }
        if f.packed[v].is_some() {
            let b = p.packed_of[v];
            assert!(b != usize::MAX, "value {v}: packed form has no buffer");
            let [c, h, w] = p.shapes[v];
            assert!(
                p.buffer_bytes[b] >= u64::from(h) * u64::from(w) * u64::from(c.div_ceil(4)) * 4,
                "value {v}: packed buffer too small"
            );
            objects.push((v, true, f.producer[v], packed_death));
        } else {
            assert_eq!(p.packed_of[v], usize::MAX);
        }
    }
    let buffer = |&(v, packed, ..): &(usize, bool, usize, usize)| {
        if packed {
            p.packed_of[v]
        } else {
            p.buffer_of[v]
        }
    };
    for (i, a) in objects.iter().enumerate() {
        for b in &objects[i + 1..] {
            if buffer(a) == buffer(b) {
                // Disjoint lifetimes: one dies at a step before the other is born.
                assert!(
                    a.3 < b.2 || b.3 < a.2,
                    "objects {a:?} and {b:?} are live together in buffer {}",
                    buffer(a)
                );
            }
        }
    }
    // The model output's float buffer is its alone.
    let out = p.buffer_of[m.output];
    assert!(objects.iter().filter(|o| buffer(o) == out).count() == 1);
}

/// The ten network vectors: every convolution the int8 simulation quantises runs a packed variant, every
/// variant the plans ask for is compiled, and the buffer plans are sane.
#[test]
#[ignore]
fn every_network_convolution_has_a_variant_and_the_int8_plans_are_sane() {
    let (dir, idx) = index();
    let mut networks = 0;
    for v in idx["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["kind"] == "network")
    {
        let name = v["name"].as_str().unwrap();
        let m = parse(&std::fs::read(dir.join(v["model"].as_str().unwrap())).unwrap()).unwrap();
        let f = super::int8::Forms::int8(&m, true).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            f.generic_steps(&m),
            0,
            "{name}: a convolution has no variant"
        );
        for i in (0..m.nodes.len()).filter(|&i| f.variant[i]) {
            let key = f.key(&m, i);
            assert!(
                super::exec::VARIANTS.iter().any(|(k, _)| *k == key),
                "{name}: node {i} needs {key:?}"
            );
        }
        // What folds: the five pilot networks' PReLUs and attention tails, their first convolution and their
        // concatenation.
        let count = |e: Epi| (0..m.nodes.len()).filter(|&i| f.tail[i].epi == e).count();
        let kind = name.split('_').nth(1).unwrap();
        let (prelu, attn) = match kind {
            "A" | "E" => (0, 5),
            "B" => (0, 4),
            "C" => (7, 0),
            "D" => (9, 0),
            _ => unreachable!(),
        };
        assert_eq!(
            (count(Epi::Prelu), count(Epi::Attn)),
            (prelu, attn),
            "{name}"
        );
        assert_eq!(
            f.fin.iter().filter(|&&x| x).count(),
            1,
            "{name}: first convolution"
        );
        assert_eq!(
            f.concat_packed.iter().filter(|&&x| x).count(),
            usize::from(attn > 0),
            "{name}: concat"
        );
        let i = dims(&v["input_shape"]);
        for size in [[i[3], i[2]], [37, 53], [1280, 720]] {
            let p = m.plan_with(size, u64::MAX, &f).unwrap();
            assert_forms_sane(&m, &f, &p);
            if size == [1280, 720] {
                println!(
                    "{name} int8 at 1280x720: {} B in {} buffers",
                    p.total_bytes,
                    p.buffer_bytes.len()
                );
            }
        }
        // The generic loop shape keeps the float forms only.
        let g = super::int8::Forms::int8(&m, false).unwrap();
        assert!(g.generic_steps(&m) > 0);
        assert_forms_sane(&m, &g, &m.plan_with(size_of(&i), u64::MAX, &g).unwrap());
        networks += 1;
    }
    assert_eq!(networks, 10);
}

fn size_of(i: &[u32]) -> [u32; 2] {
    [i[3], i[2]]
}

/// Every network file listed in `models.sha256` that `RPV_MODELS_DIR` holds (ignored: the files are not in git):
/// the listed hash, an int8 form, every convolution of the int8 plan on a packed variant (no generic loop), every
/// variant the plan asks for compiled, and sane buffer plans at 704x480 and 1280x720.
#[test]
#[ignore = "needs RPV_MODELS_DIR with the listed network files"]
fn listed_network_files_run_every_convolution_in_a_variant() {
    let dir = PathBuf::from(std::env::var_os("RPV_MODELS_DIR").expect("RPV_MODELS_DIR"));
    let mut seen = 0;
    for line in include_str!("../models.sha256").lines() {
        let Some((hash, name)) = line.split_once("  ").filter(|(_, n)| n.ends_with(".rpvnn"))
        else {
            continue;
        };
        let Ok(bytes) = std::fs::read(dir.join(name)) else {
            println!("{name}: absent from {}", dir.display());
            continue;
        };
        assert_eq!(hex(sha256(&bytes)), hash, "{name}: sha256");
        let m = parse(&bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(m.has_int8(), "{name}: no int8 form");
        let f = super::int8::Forms::int8(&m, true).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            f.generic_steps(&m),
            0,
            "{name}: a convolution has no variant"
        );
        let variants: Vec<usize> = (0..m.nodes.len()).filter(|&i| f.variant[i]).collect();
        for &i in &variants {
            let key = f.key(&m, i);
            assert!(
                super::exec::VARIANTS.iter().any(|(k, _)| *k == key),
                "{name}: node {i} needs {key:?}"
            );
        }
        for size in [[704, 480], [1280, 720]] {
            assert_forms_sane(&m, &f, &m.plan_with(size, u64::MAX, &f).unwrap());
        }
        println!(
            "{name}: scale {}, {} convolutions, {} on variants, 0 generic",
            m.scale,
            m.conv_roles().len(),
            variants.len()
        );
        seen += 1;
    }
    assert!(seen > 0, "no listed network file in {}", dir.display());
}

/// A tiny model whose forms are known by hand: conv (first, float input, no padding so it has no variant) ->
/// relu -> conv (16->16 k3, variant, the ReLU fused when it is the only reader).
#[test]
fn forms_fuse_a_relu_and_pack_what_a_variant_reads() {
    let ops = json!([
        {"op": "Conv2d", "in": ["x"], "out": "a", "cin": 3, "cout": 16, "k": 3, "stride": 1, "pad": 0,
         "dilation": 1, "groups": 1, "weight": "w1", "bias": null},
        {"op": "Act", "in": ["a"], "out": "r", "kind": "relu"},
        {"op": "Conv2d", "in": ["r"], "out": "b", "cin": 16, "cout": 16, "k": 3, "stride": 1, "pad": 1,
         "dilation": 1, "groups": 1, "weight": "w2", "bias": null},
        {"op": "Act", "in": ["b"], "out": "s", "kind": "relu"},
        {"op": "Conv2d", "in": ["s"], "out": "c", "cin": 16, "cout": 16, "k": 3, "stride": 1, "pad": 1,
         "dilation": 1, "groups": 1, "weight": "w3", "bias": null},
        {"op": "Add", "in": ["c", "s"], "out": "y"},
    ]);
    let m = tiny_model(
        &ops,
        &json!({"b": 0.5, "c": 0.25}),
        &[("w1", 3), ("w2", 16), ("w3", 16)],
    );
    let f = super::int8::Forms::int8(&m, true).unwrap();
    // Nodes: 0 conv(first), 1 relu, 2 conv b (variant), 3 relu s, 4 conv c (variant), 5 add.
    assert_eq!(f.variant, [false, false, true, false, true, false]);
    // `b` has two readers? No: only the relu, so it is fused; `s` is read by a variant and by the Add.
    assert_eq!(f.skipped, [false, false, false, true, false, false]);
    assert!(f.absent[3] && !f.absent[4]);
    // Value 2 (`r`, a float relu of a non-variant) is packed by a pass with the scale of `b`; value 4 (`s`,
    // the fused result of node 2) is written float (the Add reads it) and packed with the scale of `c`.
    assert_eq!(f.packed[2], Some(0.5));
    assert!(f.quant_pass(2));
    assert_eq!(f.packed[4], Some(0.25));
    assert!(!f.quant_pass(4) && f.float[4] && f.producer[4] == 2);
    let key = f.key(&m, 2);
    assert_eq!(
        (key.cin, key.cout, key.k, key.epi, key.fout, key.pout),
        (16, 16, 3, Epi::Relu, true, true)
    );
    // `c` is read by the Add only: float, not packed, no ReLU.
    let key = f.key(&m, 4);
    assert_eq!((key.epi, key.fout, key.pout), (Epi::None, true, false));
}

/// A model of the given ops with random-ish weights; `shapes` lists (weight name, input channels).
fn tiny_model(ops: &Value, int8: &Value, convs: &[(&str, u32)]) -> Model {
    // Weights are stored at the base offsets of `build`; use a dedicated builder instead.
    let mut tensors = Vec::new();
    let mut data: Vec<u8> = Vec::new();
    let header_len = 4096usize;
    let mut offset = header_len;
    let mut end = header_len;
    for &(name, cin) in convs {
        let len = 16 * cin as usize * 9;
        tensors.push(json!({"name": name, "dtype": "f32", "shape": [16, cin, 3, 3], "offset": offset, "len": len * 4}));
        for i in 0..len {
            data.extend_from_slice(&((((i * 7919) % 201) as f32 - 100.0) / 100.0).to_le_bytes());
        }
        offset += len * 4;
        end = offset;
        offset = offset.next_multiple_of(512);
        data.resize(offset - header_len, 0);
    }
    let header = json!({"ops": ops, "tensors": tensors, "inputs": ["x"], "outputs": ["y"],
        "train_manifest_sha256": "0", "scale": 1, "domain": "ycbcr444-coded", "crop_to_scale": true,
        "input_channels": 3, "int8": int8});
    let text = serde_json::to_vec(&header).unwrap();
    assert!(text.len() <= header_len - 12);
    let mut out = b"RPVNN\0\x01\0".to_vec();
    out.extend_from_slice(&((header_len - 12) as u32).to_le_bytes());
    out.extend_from_slice(&text);
    out.resize(header_len, b' ');
    out.extend_from_slice(&data);
    out.truncate(end);
    parse(&out).unwrap()
}

/// The immediates of every variant are the ten words `build_steps` writes, and its bindings are among the
/// ones the dispatch fills (0 input, 1 packed output, 2 and 3 the sources of an attention tail, 4 float output,
/// 5 weights).
#[test]
fn variant_immediates_and_bindings_match_the_dispatch() {
    use super::variant::{Key, wgsl};
    for (fin, epi, fout, pout, cin, px) in [
        (false, Epi::None, true, false, 16, 1),
        (false, Epi::Relu, true, true, 16, 1),
        (false, Epi::Prelu, false, true, 16, 1),
        (true, Epi::Prelu, false, true, 16, 1),
        (true, Epi::Prelu, true, true, 3, 1),
        (true, Epi::Relu, false, true, 3, 2),
        (false, Epi::Attn, true, true, 16, 1),
        (false, Epi::Add, true, false, 16, 1),
        (false, Epi::Shuffle2xAdd, true, false, 32, 1),
    ] {
        let key = Key {
            cin,
            cout: 12,
            k: 3,
            fin,
            epi,
            fout,
            pout,
            stride: 1,
            split: 0,
            px,
            tile: false,
        };
        let module = naga::front::wgsl::parse_str(&wgsl(key)).unwrap();
        let p = module
            .types
            .iter()
            .find(|(_, t)| t.name.as_deref() == Some("P"))
            .unwrap()
            .1;
        let naga::TypeInner::Struct { members, span } = &p.inner else {
            panic!("P is not a struct")
        };
        let names: Vec<_> = members.iter().map(|m| m.name.as_deref().unwrap()).collect();
        assert_eq!(
            names,
            [
                "w",
                "h",
                "w_off",
                "m_off",
                "b_off",
                "out_scale",
                "c0",
                "c0s",
                "c1",
                "c1s"
            ]
        );
        assert_eq!(*span, 40);
        let mut bindings: Vec<u32> = module
            .global_variables
            .iter()
            .filter_map(|(_, g)| g.binding.map(|b| b.binding))
            .collect();
        bindings.sort_unstable();
        let mut want = vec![0, 5];
        if epi == Epi::Attn {
            want.extend([2, 3]);
        }
        if epi == Epi::Add || epi == Epi::Shuffle2xAdd {
            want.push(2);
        }
        if pout {
            want.push(1);
        }
        if fout {
            want.push(4);
        }
        want.sort_unstable();
        assert_eq!(bindings, want, "{key:?}");
    }
}

#[test]
fn band_counts_are_the_cost_over_the_grain_rounded_up_and_capped() {
    use super::{BAND_GRAIN_MS, MAX_BANDS, band_counts};
    assert_eq!((BAND_GRAIN_MS, MAX_BANDS), (0.5, 16));
    let costs = [
        0.0,
        0.26,
        0.5,
        0.51,
        0.62,
        1.0,
        1.03,
        1.39,
        2.3,
        8.0,
        8.01,
        40.0,
        f64::NAN,
        f64::INFINITY,
    ];
    assert_eq!(
        band_counts(&costs, BAND_GRAIN_MS, MAX_BANDS),
        [1, 1, 1, 2, 2, 2, 3, 3, 5, 16, 16, 16, 1, 16]
    );
    assert_eq!(
        band_counts(&[], BAND_GRAIN_MS, MAX_BANDS),
        Vec::<u32>::new()
    );
    // a cap of 0 still leaves the step whole
    assert_eq!(band_counts(&[3.0], 0.5, 0), [1]);
}

// ---- bundle parts (`lab/nn/FORMAT.md`, "RIFE bundle") ----

/// A container of the given header keys and ops; `convs` lists (weight name, cout, cin, k), stored in that order.
fn container(keys: &Value, ops: &Value, convs: &[(&str, u32, u32, u32)]) -> Vec<u8> {
    let header_len = 4096usize;
    let (mut tensors, mut data, mut offset, mut end) =
        (Vec::new(), Vec::new(), header_len, header_len);
    for &(name, cout, cin, k) in convs {
        let len = (cout * cin * k * k) as usize;
        tensors.push(json!({"name": name, "dtype": "f32", "shape": [cout, cin, k, k], "offset": offset, "len": len * 4}));
        for i in 0..len {
            data.extend_from_slice(&((((i * 7919) % 201) as f32 - 100.0) / 100.0).to_le_bytes());
        }
        offset += len * 4;
        end = offset;
        offset = offset.next_multiple_of(512);
        data.resize(offset - header_len, 0);
    }
    let mut header = json!({"ops": ops, "tensors": tensors, "inputs": ["x"], "outputs": ["y"],
        "train_manifest_sha256": "0", "scale": 1});
    for (k, v) in keys.as_object().unwrap() {
        header[k] = v.clone();
    }
    let text = serde_json::to_vec(&header).unwrap();
    assert!(text.len() <= header_len - 12);
    let mut out = b"RPVNN\0\x01\0".to_vec();
    out.extend_from_slice(&((header_len - 12) as u32).to_le_bytes());
    out.extend_from_slice(&text);
    out.resize(header_len, b' ');
    out.extend_from_slice(&data);
    out.truncate(end);
    out
}

/// A block-shaped part: codes in, conv 32->32 + lrelu, a residual conv (`Add(conv(h), h)` + lrelu), the k2 output.
fn part_ops(slope: Value) -> Value {
    let conv = |i: &str, o: &str, w: &str, cout: u32, k: u32| {
        json!({"op": "Conv2d", "in": [i], "out": o,
        "cin": 32, "cout": cout, "k": k, "stride": 1, "pad": 1, "dilation": 1, "groups": 1, "weight": w, "bias": null})
    };
    json!([
        conv("x", "a", "w0", 32, 3),
        {"op": "Act", "in": ["a"], "out": "a1", "kind": "lrelu", "slope": slope},
        conv("a1", "b", "w1", 32, 3),
        {"op": "Add", "in": ["b", "a1"], "out": "r"},
        {"op": "Act", "in": ["r"], "out": "r1", "kind": "lrelu", "slope": 0.2},
        conv("r1", "y", "w2", 208, 2),
    ])
}
const PART_CONVS: [(&str, u32, u32, u32); 3] =
    [("w0", 32, 32, 3), ("w1", 32, 32, 3), ("w2", 208, 32, 2)];
fn part_keys(extra: Value) -> Value {
    let mut k = json!({"domain": "bundle-part", "crop_to_scale": false, "input_channels": 32,
        "input_form": "int8-codes", "residual_skip": "int8", "int8": {"a": 1.0, "b": 0.05, "y": 0.04}});
    for (n, v) in extra.as_object().unwrap() {
        if v.is_null() {
            k.as_object_mut().unwrap().remove(n);
        } else {
            k[n] = v.clone();
        }
    }
    k
}
fn part(extra: Value) -> crate::Result<Model> {
    parse(&container(
        &part_keys(extra),
        &part_ops(json!(0.2)),
        &PART_CONVS,
    ))
}

#[test]
fn bundle_part_keys_are_checked() {
    let refused = |extra: Value, ops: Value, fragment: &str| {
        reject_bytes(&container(&part_keys(extra), &ops, &PART_CONVS), fragment)
    };
    let ops = part_ops(json!(0.2));
    refused(
        json!({"input_form": "codes"}),
        ops.clone(),
        "unknown input_form",
    );
    refused(
        json!({"residual_skip": "half"}),
        ops.clone(),
        "unknown residual_skip",
    );
    refused(
        json!({"crop_to_scale": true}),
        ops.clone(),
        "crop_to_scale false",
    );
    refused(json!({"domain": "rgb"}), ops.clone(), "unsupported domain");
    for slope in [json!(0.0), json!(1.0), json!("0.2"), Value::Null] {
        refused(json!({}), part_ops(slope), "slope");
    }
    // int8-codes needs the int8 key (and four-channel quads, which 32 has).
    let mut no_int8 = part_keys(json!({}));
    no_int8.as_object_mut().unwrap().remove("int8");
    reject_bytes(
        &container(&no_int8, &ops, &PART_CONVS),
        "int8-codes input needs",
    );
    let m = part(json!({})).unwrap();
    assert!(m.bundle && m.input_codes && m.residual_skip == Some(crate::Skip::Int8));
    assert_eq!(
        m.nodes[1].op,
        Op::Act(crate::Activation::Lrelu(0.2f32.to_bits()))
    );
    // No convolution counts as the first: every one reads codes.
    assert!(
        m.conv_roles()
            .iter()
            .all(|(_, r)| *r == super::ConvRole::Quantised)
    );
    // Any other domain ignores the bundle keys, as it always did.
    let other = parse(&container(
        &part_keys(json!({"domain": "ycbcr444-coded", "crop_to_scale": true})),
        &ops,
        &PART_CONVS,
    ))
    .unwrap();
    assert!(!other.bundle && !other.input_codes && other.residual_skip.is_none());
    assert_eq!(other.conv_roles()[0].1, super::ConvRole::FirstFloat);
}

#[test]
fn bundle_part_forms_fold_lrelu_and_the_int8_skip() {
    let m = part(json!({})).unwrap();
    let f = super::int8::Forms::int8(&m, true).unwrap();
    assert_eq!(f.generic_steps(&m), 0);
    assert!(
        f.variant[0] && f.variant[2] && f.variant[5],
        "the output convolution runs a variant"
    );
    assert_eq!(
        (f.tail[0].epi, f.tail[2].epi, f.tail[5].epi),
        (Epi::Lrelu, Epi::ResL, Epi::None)
    );
    assert_eq!(
        (f.tail[0].slope, f.tail[2].slope),
        (0.2f32.to_bits(), 0.2f32.to_bits())
    );
    assert!(f.skipped[1] && f.skipped[3] && f.skipped[4]);
    // The input is only read packed: no float form, the plan's input buffer is the packed one.
    assert!(!f.float[0] && f.packed[0] == Some(1.0));
    let p = m.plan_with([37, 21], u64::MAX, &f).unwrap();
    assert_eq!((p.buffer_of[0], p.packed_of[0]), (usize::MAX, 0));
    assert_eq!(p.output_shape, [208, 22, 38]);
    assert_forms_sane(&m, &f, &p);
    for i in (0..m.nodes.len()).filter(|&i| f.variant[i]) {
        let key = f.key(&m, i);
        assert!(
            super::exec::VARIANTS.iter().any(|(k, _)| *k == key),
            "node {i}: {key:?}"
        );
    }
    // The generic loop adds the codes of h too: the Add knows its skip operand and scale.
    let g = super::int8::Forms::int8(&m, false).unwrap();
    assert_eq!(g.skip[3], Some((1, 0.05)));
    assert!(g.float[0] && g.packed[0].is_none());
    // The float path has no int8 skip.
    assert_eq!(super::int8::Forms::floats(&m).skip[3], None);
    // Without the key nothing folds into the residual add and the skip is the float h (before ce9dd42's shape).
    let plain = part(json!({"residual_skip": null})).unwrap();
    let f = super::int8::Forms::int8(&plain, true).unwrap();
    assert_eq!((f.tail[2].epi, f.skip[3]), (Epi::None, None));
    assert!(!f.skipped[3] && !f.skipped[4]);
}

/// The tail of a 2x network, `Add(PixelShuffle(conv), PixelShuffle(conv))`, runs as one shuffle-sum step that
/// reads both convolutions' outputs; the shuffles have no step and no buffer.
#[test]
fn a_sum_of_two_pixel_shuffles_runs_as_one_step() {
    let conv = |i: &str, o: &str, w: &str, cin: u32| {
        json!({"op": "Conv2d", "in": [i], "out": o, "cin": cin,
        "cout": 12, "k": 3, "stride": 1, "pad": 1, "dilation": 1, "groups": 1, "weight": w, "bias": null})
    };
    let ops = json!([
        conv("x", "a", "w0", 3),
        conv("a", "b", "w1", 12),
        {"op": "PixelShuffle", "in": ["a"], "out": "sa", "r": 2},
        {"op": "PixelShuffle", "in": ["b"], "out": "sb", "r": 2},
        {"op": "Add", "in": ["sa", "sb"], "out": "y"},
    ]);
    let keys = json!({"domain": "ycbcr444-coded", "crop_to_scale": true, "input_channels": 3, "scale": 2,
        "int8": {"b": 0.05}});
    let convs = [("w0", 12, 3, 3), ("w1", 12, 12, 3)];
    let m = parse(&container(&keys, &ops, &convs)).unwrap();
    let f = super::int8::Forms::int8(&m, true).unwrap();
    assert_eq!(f.shuffle_add[4], Some(([1, 2], 2)));
    assert!(f.skipped[2] && f.skipped[3] && !f.skipped[4]);
    assert!(f.absent[3] && f.absent[4] && f.float[1] && f.float[2]);
    let p = m.plan_with([13, 7], u64::MAX, &f).unwrap();
    assert_forms_sane(&m, &f, &p);
    // Another reader of a shuffle keeps the separate steps.
    let mut two = ops.clone();
    two[4]["out"] = json!("y0");
    two.as_array_mut()
        .unwrap()
        .push(json!({"op": "Add", "in": ["y0", "sa"], "out": "y"}));
    let m2 = parse(&container(&keys, &two, &convs)).unwrap();
    let f2 = super::int8::Forms::int8(&m2, true).unwrap();
    assert!(f2.shuffle_add.iter().all(Option::is_none) && !f2.skipped[2]);
    // The float path keeps every step.
    assert!(
        super::int8::Forms::floats(&m)
            .shuffle_add
            .iter()
            .all(Option::is_none)
    );
    // A side made by a 1x1 convolution of the float input is computed in the pass (and goes second): the
    // convolution has no step and its output no buffer; the pass reads the input.
    let ops = json!([
        {"op": "Conv2d", "in": ["x"], "out": "c", "cin": 3, "cout": 12, "k": 1, "stride": 1, "pad": 0,
         "dilation": 1, "groups": 1, "weight": "w0", "bias": null},
        conv("x", "a", "w1", 3),
        {"op": "PixelShuffle", "in": ["c"], "out": "sc", "r": 2},
        {"op": "PixelShuffle", "in": ["a"], "out": "sa", "r": 2},
        {"op": "Add", "in": ["sc", "sa"], "out": "y"},
    ]);
    let keys = json!({"domain": "ycbcr444-coded", "crop_to_scale": true, "input_channels": 3, "scale": 2,
        "int8": {"a": 0.05}});
    let m = parse(&container(
        &keys,
        &ops,
        &[("w0", 12, 3, 1), ("w1", 12, 3, 3)],
    ))
    .unwrap();
    let f = super::int8::Forms::int8(&m, true).unwrap();
    assert_eq!(
        (f.shuffle_add[4], f.shuffle_conv[4]),
        (Some(([2, 0], 2)), Some(0))
    );
    assert!(f.skipped[0] && f.absent[1] && !f.float[1] && f.float[0] && f.float[2]);
    let p = m.plan_with([13, 7], u64::MAX, &f).unwrap();
    assert_forms_sane(&m, &f, &p);
}

/// The same residual pattern in a non-bundle model is not folded (5071bd0 folded it by pattern alone).
#[test]
fn a_residual_add_outside_a_bundle_part_is_not_folded() {
    let ops = json!([
        {"op": "Conv2d", "in": ["x"], "out": "a", "cin": 3, "cout": 32, "k": 3, "stride": 1, "pad": 1,
         "dilation": 1, "groups": 1, "weight": "w0", "bias": null},
        {"op": "Act", "in": ["a"], "out": "a1", "kind": "relu"},
        {"op": "Conv2d", "in": ["a1"], "out": "b", "cin": 32, "cout": 32, "k": 3, "stride": 1, "pad": 1,
         "dilation": 1, "groups": 1, "weight": "w1", "bias": null},
        {"op": "Add", "in": ["b", "a1"], "out": "r"},
        {"op": "Act", "in": ["r"], "out": "r1", "kind": "relu"},
        {"op": "Conv2d", "in": ["r1"], "out": "y", "cin": 32, "cout": 32, "k": 3, "stride": 1, "pad": 1,
         "dilation": 1, "groups": 1, "weight": "w2", "bias": null},
    ]);
    let keys = json!({"domain": "ycbcr444-coded", "crop_to_scale": true, "input_channels": 3,
        "residual_skip": "int8", "int8": {"b": 0.05, "y": 0.04}});
    let m = parse(&container(
        &keys,
        &ops,
        &[("w0", 32, 3, 3), ("w1", 32, 32, 3), ("w2", 32, 32, 3)],
    ))
    .unwrap();
    let f = super::int8::Forms::int8(&m, true).unwrap();
    assert!(
        f.variant[2] && !f.variant[5],
        "the output convolution keeps the generic loop"
    );
    assert_eq!((f.tail[2].epi, f.skip[3]), (Epi::None, None));
}

/// The sum of a 1x model's output convolution and its input (either order) runs in that convolution; a sum with
/// anything else, or of a model that upscales, stays a step.
#[test]
fn a_1x_models_last_sum_runs_in_its_output_convolution() {
    let forms = |sum: [&str; 2], scale: u32| {
        let conv = |i: &str, o: &str, w: &str, cin: u32, cout: u32| {
            json!({"op": "Conv2d", "in": [i], "out": o,
            "cin": cin, "cout": cout, "k": 3, "stride": 1, "pad": 1, "dilation": 1, "groups": 1, "weight": w, "bias": null})
        };
        let ops = json!([
            conv("x", "a", "w0", 3, 24),
            {"op": "Act", "in": ["a"], "out": "r", "kind": "relu"},
            conv("r", "b", "w1", 24, 3),
            {"op": "Act", "in": ["x"], "out": "z", "kind": "relu"},
            {"op": "Add", "in": sum, "out": "y"},
        ]);
        let keys = json!({"domain": "ycbcr444-coded", "crop_to_scale": true, "input_channels": 3, "scale": scale,
            "int8": {"b": 0.05}});
        let m = parse(&container(
            &keys,
            &ops,
            &[("w0", 24, 3, 3), ("w1", 3, 24, 3)],
        ))
        .unwrap();
        let f = super::int8::Forms::int8(&m, true).unwrap();
        let p = m.plan_with([37, 21], u64::MAX, &f).unwrap();
        assert_forms_sane(&m, &f, &p);
        (f.tail[2].epi, f.skipped[4], f.key(&m, 2))
    };
    for sum in [["b", "x"], ["x", "b"]] {
        let (epi, skipped, key) = forms(sum, 1);
        assert_eq!(
            (epi, skipped, key.fout, key.pout),
            (Epi::Add, true, true, false)
        );
        assert!(
            super::exec::VARIANTS.iter().any(|(k, _)| *k == key),
            "{key:?}"
        );
    }
    assert!(!forms(["b", "z"], 1).1);
    assert!(!forms(["b", "x"], 2).1);
}

fn bundle_dirs() -> (PathBuf, PathBuf) {
    let at = |var: &str, default: &str| {
        std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/completa-anime/motor")
                .join(default)
        })
    };
    let (b, v) = (
        at("RPV_NN_BUNDLE", "bundle"),
        at("RPV_NN_BUNDLE_VECTORS", "vectors-4b"),
    );
    assert!(
        b.join("rife426.json").is_file() && v.join("index.json").is_file(),
        "no bundle at {} or vectors at {}; write them with lab/nn/rife/rife_export.py and rife_vectors.py",
        b.display(),
        v.display()
    );
    (b, v)
}

/// The six files of the RIFE 4.26 bundle on the crop cases (ignored: need the bundle and its vectors, see
/// `bundle_dirs`): each file matches the manifest, every convolution runs a variant with the expected tail, the
/// int8 skip is on every residual add, and the plan's input and output shapes are the stored tensors'.
/// Equality of the outputs is `rpv-nn-check bundle` (GPU).
#[test]
#[ignore]
fn rife_bundle_parts_run_in_the_fast_path_on_the_crop_cases() {
    let (bdir, vdir) = bundle_dirs();
    let man: Value =
        serde_json::from_slice(&std::fs::read(bdir.join("rife426.json")).unwrap()).unwrap();
    let idx: Value =
        serde_json::from_slice(&std::fs::read(vdir.join("index.json")).unwrap()).unwrap();
    let crops: Vec<&Value> = idx["cases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| !c["crop"].is_null())
        .collect();
    assert_eq!(crops.len(), 3);
    let mut files = vec![("head".to_owned(), &man["head"])];
    for b in man["blocks"].as_array().unwrap() {
        files.push((format!("block{}", b["index"]), b));
    }
    for (name, entry) in files {
        let bytes = std::fs::read(bdir.join(format!("{name}.rpvnn"))).unwrap();
        assert_eq!(
            hex(sha256(&bytes)),
            entry["sha256"].as_str().unwrap(),
            "{name}: sha256"
        );
        let m = parse(&bytes).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let head = name == "head";
        assert!(m.bundle && m.input_codes == !head, "{name}");
        let f = super::int8::Forms::int8(&m, true).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(
            f.generic_steps(&m),
            0,
            "{name}: a convolution has no variant"
        );
        let convs: Vec<usize> = m.conv_roles().iter().map(|r| r.0).collect();
        assert!(
            convs.iter().all(|&i| f.variant[i]),
            "{name}: every convolution runs a variant"
        );
        assert!(
            f.fin[0] == head,
            "{name}: float input only for the head's cnn0"
        );
        let count = |e: Epi| convs.iter().filter(|&&i| f.tail[i].epi == e).count();
        let adds = (0..m.nodes.len())
            .filter(|&i| matches!(m.nodes[i].op, Op::Add))
            .count();
        if head {
            assert_eq!(
                (count(Epi::Lrelu), count(Epi::None), adds),
                (3, 1, 0),
                "{name}"
            );
        } else {
            assert_eq!(
                (count(Epi::Lrelu), count(Epi::ResL), count(Epi::None)),
                (2, 8, 1),
                "{name}"
            );
            assert_eq!(
                f.skip.iter().filter(|s| s.is_some()).count(),
                8,
                "{name}: int8 skips"
            );
            assert!(
                !f.float[0] && f.packed[0] == Some(1.0),
                "{name}: packed codes in"
            );
        }
        for i in (0..m.nodes.len()).filter(|&i| f.variant[i]) {
            let key = f.key(&m, i);
            assert!(
                super::exec::VARIANTS.iter().any(|(k, _)| *k == key),
                "{name}: node {i} needs {key:?}"
            );
        }
        for case in &crops {
            let shape = |t: &str| -> Vec<u32> {
                let t = case["tensors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|x| x["name"] == t)
                    .unwrap();
                dims(&t["shape"])
            };
            let (i, o) = if head {
                (shape("rgb0"), shape("head0_k2"))
            } else {
                (
                    shape(&format!("{name}_codes")),
                    shape(&format!("{name}_k2")),
                )
            };
            let p = m.plan_with([i[2], i[1]], NN_BUDGET, &f).unwrap();
            assert_eq!(
                (p.shapes[0].to_vec(), p.output_shape.to_vec()),
                (i, o),
                "{name} {}",
                case["name"]
            );
            assert_forms_sane(&m, &f, &p);
        }
    }
}

/// A manifest with what the compiled RIFE passes bake in (gains 1, the mask's 1/16, scales 1/128).
fn rife_manifest() -> Value {
    use super::rife_wgsl::{SCALES, kinds};
    let sha = "ab".repeat(32);
    let blocks: Vec<Value> = (0..5)
        .map(|i| {
            let k = kinds(i);
            json!({
                "index": i, "file": format!("block{i}.rpvnn"), "sha256": sha, "s": SCALES[i], "cin": k.len(),
                "timestep_code": 64, "output_channels": 208,
                "channels": k.iter().enumerate().map(|(n, kind)| json!({
                    "n": n, "kind": kind, "src": super::rife::src(i, n), "gain": if *kind == "mask" { 0.0625 } else { 1.0 }
                })).collect::<Vec<_>>(),
                "quads": k.chunks(4).map(|q| json!({"kinds": q, "max": 1.0, "scale": 1.0 / 128.0})).collect::<Vec<_>>(),
            })
        })
        .collect();
    let order: Vec<Value> = (0..208)
        .map(|n| {
            let (p, r) = (n / 52, n % 52);
            let (sub, ch) = if r < 16 {
                (r / 4, r % 4)
            } else if r < 20 {
                (r - 16, 4)
            } else {
                ((r - 20) / 8, 5 + (r - 20) % 8)
            };
            json!({"phase": p, "sub": sub, "ch": ch})
        })
        .collect();
    json!({"pad_multiple": 64, "head": {"file": "head.rpvnn", "sha256": sha}, "blocks": blocks,
        "block_output_order": order})
}

fn rife_parse(m: &Value) -> crate::Result<[super::rife::Part; 6]> {
    let bytes = serde_json::to_vec(m).unwrap();
    super::rife::parse_manifest(&bytes, &sha256(&bytes))
}

#[test]
fn rife_manifest_rules() {
    let parts = rife_parse(&rife_manifest()).unwrap();
    assert_eq!(parts[0].file, "head.rpvnn");
    assert_eq!(parts[0].sha256, [0xab; 32]);
    assert!(parts[0].params.is_empty());
    assert_eq!(parts[1].params.len(), 4 * 8);
    // Block 1, quad 1 (img1 x3, mask): gains 1, 1, 1, 1/16, then the scale four times.
    assert_eq!(
        parts[2].params[8..16],
        [
            1.0, 1.0, 1.0, 0.0625, 0.0078125, 0.0078125, 0.0078125, 0.0078125
        ]
    );
    let bytes = serde_json::to_vec(&rife_manifest()).unwrap();
    assert!(matches!(
        super::rife::parse_manifest(&bytes, &[0; 32]),
        Err(Error::Sha256Mismatch)
    ));
    let refused = |edit: &dyn Fn(&mut Value)| {
        let mut m = rife_manifest();
        edit(&mut m);
        assert!(
            matches!(rife_parse(&m), Err(Error::Invalid(_))),
            "accepted {m}"
        );
    };
    refused(&|m| m["pad_multiple"] = json!(32));
    refused(&|m| m["head"]["file"] = json!("../head.rpvnn"));
    refused(&|m| m["head"]["file"] = json!("x/head.rpvnn"));
    refused(&|m| m["head"]["sha256"] = json!("ab"));
    refused(&|m| m["blocks"][2]["s"] = json!(8));
    refused(&|m| m["blocks"][3]["cin"] = json!(16));
    refused(&|m| m["blocks"][0]["timestep_code"] = json!(63));
    refused(&|m| m["blocks"][4]["output_channels"] = json!(204));
    refused(&|m| m["blocks"][1]["channels"][4]["kind"] = json!("img0"));
    refused(&|m| m["blocks"][1]["quads"][0]["kinds"][3] = json!("zero"));
    refused(&|m| m["blocks"][1]["channels"][9]["gain"] = json!(0.0));
    // The source channels the passes bake: img0 written as 2, 1, 0; a permuted flow; out of range; none for 15.
    refused(&|m| m["blocks"][1]["channels"][0]["src"] = json!(2));
    refused(&|m| m["blocks"][2]["channels"][24]["src"] = json!(25));
    refused(&|m| m["blocks"][3]["channels"][27]["src"] = json!(99));
    refused(&|m| m["blocks"][0]["channels"][7]["src"] = json!(15));
    refused(&|m| m["blocks"][4]["channels"][7]["src"] = Value::Null);
    refused(&|m| m["blocks"][1]["quads"][2]["scale"] = json!(-1.0));
    // A scale that makes the pass write another timestep code than the manifest's.
    refused(&|m| m["blocks"][0]["quads"][0]["scale"] = json!(0.0079));
    refused(&|m| {
        m["blocks"]
            .as_array_mut()
            .unwrap()
            .pop()
            .map(|_| ())
            .unwrap()
    });
    refused(&|m| m["block_output_order"].as_array_mut().unwrap().swap(3, 4));
}

#[test]
fn rife_steps_and_picture_cache() {
    use super::rife::{Cache, Counters, Step, step_list};
    let (steps, push) = step_list(3, [2, 1, 1, 1, 4], true);
    assert_eq!(push, 4);
    assert_eq!(
        steps[..push],
        [Step::Pass(0), Step::Head(0), Step::Head(1), Step::Head(2)]
    );
    assert_eq!(steps.len(), push + 5 + 9 + 4);
    assert_eq!(
        steps[push..push + 3],
        [Step::Pass(1), Step::Block(0, 0), Step::Block(0, 1)]
    );
    // The fit, hold and close passes feed the final pass.
    assert_eq!(
        steps[steps.len() - 4..],
        [Step::Pass(7), Step::Pass(8), Step::Pass(9), Step::Pass(6)]
    );
    let mut c = Cache::default();
    // Every step the push handed out, recorded in order and submitted (what the player does).
    let all = |c: &mut Cache| {
        let n = if c.pair_handed_out() {
            steps.len()
        } else {
            push
        };
        let g = c.generation;
        record(c, &steps, push, g, 0..n).unwrap();
        c.confirm(g);
    };
    let counted = |pushed, heads, pairs| Counters {
        pushed,
        heads,
        pairs,
    };
    // (a, b) then (b, a): three pictures, three head runs, two pairs, the slot alternating.
    assert!(!c.push(false));
    assert_eq!(c.newest, 1);
    all(&mut c);
    assert!(c.push(false));
    all(&mut c);
    assert!(c.push(false));
    all(&mut c);
    assert_eq!(c.counters, counted(3, 3, 2));
    assert!(!c.push(true), "a scene cut runs no pair");
    all(&mut c);
    assert_eq!(c.counters, counted(4, 4, 2));
    c.reset();
    assert!(!c.push(false), "nothing to pair after a seek");
    all(&mut c);
    assert!(c.push(false));
    all(&mut c);
    assert_eq!(c.counters, counted(6, 6, 3));
    // An abandoned prefix (colour pass and part of the head, not the last head step) keeps no picture.
    assert!(c.push(false));
    let abandoned = c.generation;
    record(&mut c, &steps, push, abandoned, 0..push - 1).unwrap();
    c.confirm(abandoned);
    assert!(
        !c.push(false),
        "a push after an abandoned prefix pairs nothing"
    );
    assert_eq!(
        c.counters,
        counted(8, 6, 3),
        "nothing of the abandoned pair ran"
    );
    // A stale range is refused, the latest accepted.
    assert!(record(&mut c, &steps, push, abandoned, 0..1).is_err());
    all(&mut c);
    assert_eq!(c.counters, counted(8, 7, 3));
    assert!(c.push(false));
    let before = c.generation;
    c.reset();
    assert!(
        record(&mut c, &steps, push, before, 0..1).is_err(),
        "a reset refuses the ranges handed out before it"
    );
    assert!(
        !c.push(false),
        "a seek keeps nothing, even if old steps were recorded"
    );
    assert_eq!(c.counters.pairs, 3);
}

/// What `Rife::record` does to the cache: the range admitted (else nothing recorded), each step marked, the
/// next range's start moved.
fn record(
    c: &mut super::rife::Cache,
    steps: &[super::rife::Step],
    push: usize,
    generation: u64,
    range: std::ops::Range<usize>,
) -> crate::Result<()> {
    c.admit(generation, &range, steps.len(), push, false)?;
    for i in range.clone() {
        c.recorded(steps[i], 2, i + 1 == steps.len());
    }
    c.advance(range.end);
    Ok(())
}

#[test]
fn rife_pair_steps_are_refused_after_open_reset_and_cut() {
    use super::rife::{Cache, step_list};
    let (steps, push) = step_list(3, [2, 1, 1, 1, 4], true);
    let n = steps.len();
    let mut c = Cache::default();
    // Before any push: nothing is admitted.
    let g = c.generation;
    assert!(record(&mut c, &steps, push, g, 0..1).is_err());
    // First picture after open: its own steps only.
    assert!(!c.push(false));
    let g = c.generation;
    assert!(
        record(&mut c, &steps, push, g, 0..n).is_err(),
        "pair steps after open"
    );
    assert_eq!(c.counters.heads, 0, "a refused range records nothing");
    record(&mut c, &steps, push, g, 0..push).unwrap();
    assert!(record(&mut c, &steps, push, g, push..push + 1).is_err());
    c.confirm(g);
    // A cut push pairs nothing even with a stored picture.
    assert!(!c.push(true));
    let g = c.generation;
    assert!(
        record(&mut c, &steps, push, g, 0..n).is_err(),
        "pair steps after a cut"
    );
    record(&mut c, &steps, push, g, 0..push).unwrap();
    c.confirm(g);
    // With a pair the whole range is admitted.
    assert!(c.push(false));
    let g = c.generation;
    record(&mut c, &steps, push, g, 0..n).unwrap();
    c.confirm(g);
    // After a reset, the next push is a first picture again.
    c.reset();
    assert!(!c.push(false));
    let g = c.generation;
    assert!(
        record(&mut c, &steps, push, g, 0..n).is_err(),
        "pair steps after a reset"
    );
    assert!(record(&mut c, &steps, push, g, 0..push).is_ok());
    assert_eq!(c.counters.pairs, 1);
}

#[test]
fn rife_a_picture_pairs_only_once_its_submit_is_confirmed() {
    use super::rife::{Cache, Stored, step_list};
    let (steps, push) = step_list(3, [2, 1, 1, 1, 4], true);
    let n = steps.len();
    let stored = |c: &mut Cache| {
        c.push(false);
        let g = c.generation;
        record(c, &steps, push, g, 0..push).unwrap();
        c.confirm(g);
    };
    // Recorded and abandoned (a failed submit, a dropped command buffer): no pair, no later range.
    let mut c = Cache::default();
    c.push(false);
    let g = c.generation;
    record(&mut c, &steps, push, g, 0..push).unwrap();
    assert_eq!(c.stored, Stored::Recorded);
    c.abandon();
    assert_eq!(c.stored, Stored::Nothing);
    assert!(
        record(&mut c, &steps, push, g, push..push).is_err(),
        "nothing after an abandon"
    );
    c.confirm(g);
    assert!(!c.push(false), "an abandoned picture does not pair");
    // Recorded, neither confirmed nor abandoned: no pair either.
    let mut c = Cache::default();
    c.push(false);
    let g = c.generation;
    record(&mut c, &steps, push, g, 0..push).unwrap();
    assert!(!c.push(false), "an unconfirmed picture does not pair");
    // A confirmation of an older push stores nothing of the new one.
    let g2 = c.generation;
    record(&mut c, &steps, push, g2, 0..push).unwrap();
    c.confirm(g);
    assert_eq!(c.stored, Stored::Recorded);
    // Recorded and confirmed: it pairs, in ranges over several submits.
    let mut c = Cache::default();
    stored(&mut c);
    assert!(c.push(false), "a confirmed picture pairs");
    let g = c.generation;
    record(&mut c, &steps, push, g, 0..push + 2).unwrap();
    c.confirm(g);
    // A later slice of the pair fails: the confirmed picture stays, the pair is gone.
    record(&mut c, &steps, push, g, push + 2..n - 1).unwrap();
    c.abandon();
    assert_eq!(c.stored, Stored::Confirmed);
    assert!(record(&mut c, &steps, push, g, n - 1..n).is_err());
    assert_eq!(c.counters.pairs, 0);
    assert!(
        c.push(false),
        "the stored picture still pairs with the next one"
    );
}

#[test]
fn rife_ranges_that_skip_or_go_back_are_refused() {
    use super::rife::{Cache, step_list};
    let (steps, push) = step_list(3, [2, 1, 1, 1, 4], true);
    let n = steps.len();
    let mut c = Cache::default();
    c.push(false);
    let g = c.generation;
    record(&mut c, &steps, push, g, 0..push).unwrap();
    c.confirm(g);
    assert!(c.push(false));
    let g = c.generation;
    assert!(
        record(&mut c, &steps, push, g, 1..push).is_err(),
        "skips the first step"
    );
    record(&mut c, &steps, push, g, 0..2).unwrap();
    record(&mut c, &steps, push, g, 2..2).unwrap();
    assert!(
        record(&mut c, &steps, push, g, 3..push).is_err(),
        "skips a step"
    );
    assert!(
        record(&mut c, &steps, push, g, 1..push).is_err(),
        "goes back"
    );
    assert!(
        record(&mut c, &steps, push, g, 0..n).is_err(),
        "starts over"
    );
    #[allow(clippy::reversed_empty_ranges)]
    let backwards = 3..2;
    assert!(
        c.admit(g, &backwards, n, push, false).is_err(),
        "backwards range"
    );
    assert!(
        c.admit(g, &(2..n + 1), n, push, false).is_err(),
        "past the steps"
    );
    // A tool's replay runs steps already run, wholly before the next range.
    assert!(c.admit(g, &(0..2), n, push, true).is_ok());
    assert!(
        c.admit(g, &(1..3), n, push, true).is_err(),
        "a replay of steps not yet run"
    );
    record(&mut c, &steps, push, g, 2..n).unwrap();
    assert_eq!(c.counters.pairs, 1);
}

#[test]
fn frame_in_refuses_a_crop_past_the_views() {
    use super::frame::frame_in_crop;
    let size = [1920, 1080];
    assert!(frame_in_crop(size, [1920, 1088], [0, 0]).is_ok());
    assert!(
        frame_in_crop(size, [1920, 1088], [0, 8]).is_ok(),
        "the last rows of a 1088 frame"
    );
    assert!(
        frame_in_crop(size, [1920, 1088], [0, 10]).is_err(),
        "two rows past the bottom"
    );
    assert!(
        frame_in_crop(size, [1920, 1088], [2, 0]).is_err(),
        "two columns past the right"
    );
    assert!(
        frame_in_crop(size, [1918, 1080], [0, 0]).is_err(),
        "views smaller than the picture"
    );
    assert!(
        frame_in_crop(size, [u32::MAX, 1088], [u32::MAX - 1, 0]).is_err(),
        "overflow"
    );
    assert!(
        frame_in_crop(size, [1920, 1088], [0, 7]).is_err(),
        "odd crop"
    );
}

/// A key-less model with a 64->64 3x3 convolution: ce9dd42 listed that shape for RIFE (split output), a bundle
/// part's form; a model outside a bundle reads its own line (`n` in `variants.txt`, the SD restoration network's),
/// never RIFE's, and a bundle part never reads that one.
#[test]
fn a_rife_shape_outside_a_bundle_part_reads_its_own_line() {
    let conv = |i: &str, o: &str, cin: u32, cout: u32, w: &str| {
        json!({"op": "Conv2d", "in": [i], "out": o, "cin": cin, "cout": cout, "k": 3, "stride": 1, "pad": 1,
            "dilation": 1, "groups": 1, "weight": w, "bias": null})
    };
    let ops = json!([
        conv("x", "a", 3, 64, "w0"),
        {"op": "Act", "in": ["a"], "out": "a1", "kind": "relu"},
        conv("a1", "b", 64, 64, "w1"),
        {"op": "Act", "in": ["b"], "out": "b1", "kind": "relu"},
        conv("b1", "y", 64, 4, "w2"),
    ]);
    let keys = json!({"domain": "ycbcr444-coded", "crop_to_scale": true, "input_channels": 3,
        "int8": {"b": 0.05, "y": 0.04}});
    let m = parse(&container(
        &keys,
        &ops,
        &[("w0", 64, 3, 3), ("w1", 64, 64, 3), ("w2", 4, 64, 3)],
    ))
    .unwrap();
    assert!(!m.bundle);
    let f = super::int8::Forms::int8(&m, true).unwrap();
    assert!(f.variant[2], "64->64 k3 runs the standalone line");
    let key = f.key(&m, 2);
    assert_eq!(
        (key.split, key.px, key.tile, key.epi),
        (4, 2, true, Epi::Relu),
        "{key:?}"
    );
    assert!(super::exec::VARIANTS.iter().any(|(k, _)| *k == key));
    // The bundle's lines are what they were: RIFE's split form only, no standalone line.
    assert!(super::int8::shapes(true).any(|s| s == [64, 64, 3, 1]));
    assert_eq!(
        super::int8::shapes(true)
            .filter(|s| *s == [64, 64, 3, 1])
            .count(),
        1
    );
    assert!(!super::int8::shapes(true).any(|s| s == [64, 12, 3, 1]));
    assert!(super::int8::shapes(false).any(|s| s == [64, 12, 3, 1]));
}

#[test]
fn rife_passes_compile_and_validate() {
    use super::rife_wgsl::{kinds, passes};
    let dir = std::path::PathBuf::from(env!("OUT_DIR"));
    for (i, (name, source)) in passes().iter().enumerate() {
        let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{name}: {e}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        if let Some(rest) = name.strip_prefix("input") {
            let p32 = rest.ends_with("_p32");
            let idx: usize = rest
                .trim_end_matches("_p32")
                .trim_end_matches("_tmu")
                .parse()
                .unwrap_or_else(|_| panic!("bad input pass {name}"));
            if idx == 0 {
                assert_eq!(source.matches("dst[").count(), 1, "{name}");
            } else if p32 {
                assert_eq!(source.matches("dst[o").count(), 2, "{name}");
            } else {
                assert_eq!(
                    source.matches("dst[o + ").count(),
                    kinds(idx).len() / 4,
                    "{name}"
                );
            }
        }
        // No builtin that may fuse or reorder what FORMAT spells out (`colour_yuv_head0*` preserves `wgsl_first_s2` `fma` order).
        assert!(
            !source.contains("mix(")
                && !source.contains("smoothstep")
                && (name == "colour_yuv_head0"
                    || name == "colour_yuv_head0_tmu"
                    || !source.contains("fma")),
            "{name}"
        );
        if i == 0 {
            // Every padded texel reads the w x h source at its clamped coordinate (edge repeated, no zero branch).
            assert!(
                source.contains("src[min(id.y, p.h - 1u) * p.w + min(id.x, p.w - 1u)]")
                    && !source.contains("id.x < p.w"),
                "{name}: padding must repeat the picture's edge"
            );
        }
        let compressed = std::fs::read(dir.join(format!("nn-rife-{name}.spv.z"))).unwrap();
        let words = crate::decode_spv(&compressed).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(
            !words.is_empty() && words[0] == 0x0723_0203u32,
            "{name}: header"
        );
        let spv: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let target_env = if source.contains("pack4xI8") || source.contains("dot4I8Packed") {
            "vulkan1.3"
        } else {
            "vulkan1.1"
        };
        if let Ok(mut child) = std::process::Command::new("spirv-val")
            .args(["--target-env", target_env, "-"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&spv).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

#[test]
fn camflow_passes_compile_and_validate() {
    use super::camflow_wgsl::{kinds, passes};
    let dir = std::path::PathBuf::from(env!("OUT_DIR"));
    for (name, source) in passes() {
        let module =
            naga::front::wgsl::parse_str(&source).unwrap_or_else(|e| panic!("{name}: {e}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        if let Some(rest) = name.strip_prefix("input") {
            let p32 = rest.ends_with("_p32");
            let idx: usize = rest
                .trim_end_matches("_fp32")
                .trim_end_matches("_p32")
                .parse()
                .unwrap_or_else(|_| panic!("bad input pass {name}"));
            if p32 {
                assert_eq!(source.matches("dst[o").count(), 2, "{name}");
            } else {
                assert_eq!(
                    source.matches("dst[o + ").count(),
                    kinds(idx).len() / 4,
                    "{name}"
                );
            }
        }
        if name != "pack_flow" && name != "pack_meta" {
            assert!(!source.contains("smoothstep"), "{name}");
        }
        let compressed = std::fs::read(dir.join(format!("nn-camflow-{name}.spv.z"))).unwrap();
        let words = crate::decode_spv(&compressed).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(
            !words.is_empty() && words[0] == 0x0723_0203u32,
            "{name}: header"
        );
        let spv: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let target_env = if source.contains("pack4xI8") || source.contains("dot4I8Packed") {
            "vulkan1.3"
        } else {
            "vulkan1.1"
        };
        if let Ok(mut child) = std::process::Command::new("spirv-val")
            .args(["--target-env", target_env, "-"])
            .stdin(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(&spv).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

#[test]
fn preload_block_clamps_hx_hy_before_plus_one() {
    let sources = [
        ("rife input4", super::rife_wgsl::input_wgsl(4)),
        ("rife fit", super::rife_wgsl::fit_wgsl()),
        ("rife final", super::rife_wgsl::final_wgsl()),
        (
            "camflow input3",
            super::camflow_wgsl::input_wgsl(3, false, false),
        ),
    ];
    for (name, src) in sources {
        assert!(
            src.contains("), 0) + 1,"),
            "{name} must clamp hx/hy to >= 0 before adding 1"
        );
        assert!(
            !src.contains(")) + 1, 0)"),
            "{name} still adds 1 before clamping hx/hy to >= 0"
        );
    }
}

#[test]
fn motion_preloads_cover_bilinear_neighbors_at_both_edges() {
    use super::{camflow_wgsl, rife_wgsl};
    // Evaluate the emitted bounds as WGSL constants on a 64x64 canvas. Even a
    // zero-weight neighbor is fetched by mix4 and must have been initialized.
    for (pass, src, wg_w, wg_h) in [
        ("input4", rife_wgsl::input_wgsl(4), 8u32, 8u32),
        ("fit", rife_wgsl::fit_wgsl(), 8, 8),
        ("final", rife_wgsl::final_wgsl(), 8, 8),
        ("final_420", rife_wgsl::final_420_wgsl(), 16, 8),
        ("camflow", camflow_wgsl::input_wgsl(3, false, false), 16, 16),
    ] {
        let boxes: Vec<_> = src.split("let lx = ").skip(1).collect();
        assert_eq!(boxes.len(), if pass == "camflow" { 3 } else { 4 });
        for (bounds, scale) in boxes.iter().zip(rife_wgsl::SCALES) {
            let (expr, _) = bounds.split_once("let ew = ").unwrap();
            let grid = 64 / scale;
            let last_x = 64 / wg_w - 1;
            let last_y = 64 / wg_h - 1;
            for (x, y) in [(0, 0), (last_x, 0), (0, last_y), (last_x, last_y), (1, 1)] {
                let neighbors = |g, span| {
                    let start = g * span;
                    let index = |px: u32| (px + scale / 2) / scale;
                    (
                        index(start).saturating_sub(1),
                        index(start + span - 1).clamp(1, grid - 1),
                    )
                };
                let ((lx, hx), (ly, hy)) = (neighbors(x, wg_w), neighbors(y, wg_h));
                let check = format!(
                    "const wg_id = vec2<u32>({x}u, {y}u);
                     const lx = {expr}
                     const_assert lx == {lx}u && hx == {hx}u && ly == {ly}u && hy == {hy}u;"
                )
                .replace("let ", "const ")
                .replace("p.pw", "64u")
                .replace("p.ph", "64u");
                naga::front::wgsl::parse_str(&check).unwrap_or_else(|e| {
                    panic!(
                        "{pass} scale {scale} group ({x},{y}): {}",
                        e.emit_to_string(&check)
                    )
                });
            }
        }
    }
}

#[test]
#[ignore = "needs the RIFE bundle (lab/nn/rife/rife_export.py) and its vectors"]
fn rife_bundle_manifest_parses_with_the_vectors_sha() {
    let (b, v) = bundle_dirs();
    let index: Value =
        serde_json::from_slice(&std::fs::read(v.join("index.json")).unwrap()).unwrap();
    let bytes = std::fs::read(b.join("rife426.json")).unwrap();
    assert_eq!(
        hex(sha256(&bytes)),
        index["bundle_manifest_sha256"].as_str().unwrap()
    );
    let parts = super::rife::parse_manifest(&bytes, &sha256(&bytes)).unwrap();
    for p in &parts {
        assert_eq!(
            sha256(&std::fs::read(b.join(&p.file)).unwrap()),
            p.sha256,
            "{}",
            p.file
        );
    }
    assert_eq!(
        parts.iter().map(|p| p.params.len()).collect::<Vec<_>>(),
        [0, 32, 56, 56, 56, 56]
    );
}

#[test]
fn the_hold_switch_drops_the_hold_and_close_passes_and_nothing_else() {
    use super::rife::{RIFE_HOLD, Step, parse_hold, step_list};
    let (on, push) = step_list(3, [2, 1, 1, 1, 4], true);
    let (off, push_off) = step_list(3, [2, 1, 1, 1, 4], false);
    assert_eq!(push, push_off);
    assert_eq!(
        on.iter()
            .filter(|s| !matches!(s, Step::Pass(8 | 9)))
            .collect::<Vec<_>>(),
        off.iter().collect::<Vec<_>>()
    );
    assert_eq!(on.len(), off.len() + 2);
    assert_eq!(off[off.len() - 2..], [Step::Pass(7), Step::Pass(6)]);
    assert!(parse_hold(None) == RIFE_HOLD && parse_hold(Some(" 1 ")) && !parse_hold(Some("0")));
    for bad in ["", "x", "2", "off"] {
        assert_eq!(parse_hold(Some(bad)), RIFE_HOLD, "{bad:?}");
    }
    // The final pass reads the hold texels in one place, under the switch.
    let wgsl = super::rife_wgsl::final_wgsl();
    assert_eq!(wgsl.matches("holds(px, py)").count(), 1);
    assert!(wgsl.contains("if ((p.hold & 1u) != 0u) { hs = holds(px, py); }"));
}

#[test]
fn instant_flow_split_steps_splits_at_input4() {
    use super::rife::{Step, split_instant_flow_steps, step_list};
    let (steps, push) = step_list(3, [2, 1, 1, 1, 4], true);
    let (half1, half2) = split_instant_flow_steps(&steps, push);
    assert!(!half1.is_empty());
    assert!(!half2.is_empty());
    assert_eq!(half1.start, push);
    assert_eq!(half1.end, half2.start);
    assert_eq!(steps[half1.start], Step::Pass(1));
    assert_eq!(steps[half2.start], Step::Pass(5));
    assert_eq!(steps[half2.end], Step::Pass(7));
    assert!(!steps[half1.clone()].contains(&Step::Pass(5)));
    assert!(!steps[half2.clone()].contains(&Step::Pass(7)));
}

#[test]
fn prune_block4_feat_keeps_only_80_flow_and_mask_channels() {
    let per_o = 32 * 2 * 2;
    let w_data: Vec<f32> = (0..208 * per_o).map(|i| i as f32 * 0.25).collect();
    let b_data: Vec<f32> = (0..208).map(|i| -(i as f32)).collect();
    let mut header = json!({
        "ops": [
            {"op": "Conv2d", "in": ["x"], "out": "y", "cin": 32, "cout": 208, "k": 2, "stride": 1, "pad": 1,
             "dilation": 1, "groups": 1, "weight": "w", "bias": "b"},
        ],
        "tensors": [
            {"name": "w", "dtype": "f32", "shape": [208, 32, 2, 2], "offset": HEADER_END, "len": w_data.len() * 4},
            {"name": "b", "dtype": "f32", "shape": [208], "offset": HEADER_END + w_data.len() * 4, "len": b_data.len() * 4},
        ],
        "inputs": ["x"], "outputs": ["y"], "train_manifest_sha256": "0", "scale": 1,
        "domain": "ycbcr444-coded", "crop_to_scale": true, "input_channels": 32,
    });
    let text = serde_json::to_vec(&header).unwrap();
    let mut bytes = b"RPVNN\0\x01\0".to_vec();
    bytes.extend_from_slice(&((HEADER_END - 12) as u32).to_le_bytes());
    bytes.extend_from_slice(&text);
    bytes.resize(HEADER_END, b' ');
    for v in w_data.iter().chain(&b_data) {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    header["unused"] = Value::Null;
    let mut model = Model::parse(&bytes, &sha256(&bytes)).unwrap();
    model.prune_block4_feat().unwrap();
    assert_eq!(
        model.nodes[0].op,
        Op::Conv2d {
            cin: 32,
            cout: 80,
            k: 2,
            stride: 1,
            pad: 1,
            dilation: 1,
            groups: 1,
        }
    );
    let w_idx = model.nodes[0].weight.unwrap();
    let b_idx = model.nodes[0].bias.unwrap();
    assert_eq!(model.consts[w_idx].data.len(), 80 * per_o);
    assert_eq!(model.consts[b_idx].data.len(), 80);
    for phase in 0..4usize {
        for at in 0..20usize {
            let new_o = phase * 20 + at;
            let old_o = phase * 52 + at;
            assert_eq!(model.consts[b_idx].data[new_o], b_data[old_o]);
            assert_eq!(
                &model.consts[w_idx].data[new_o * per_o..(new_o + 1) * per_o],
                &w_data[old_o * per_o..(old_o + 1) * per_o]
            );
        }
    }
}

#[test]
fn wgsl_first_s2_and_fused_rife_passes_compile_with_naga() {
    let key = crate::variant::Key {
        cin: 3,
        cout: 16,
        k: 3,
        fin: true,
        epi: Epi::Lrelu,
        fout: false,
        pout: true,
        stride: 2,
        split: 0,
        px: 1,
        tile: false,
    };
    let wgsl = crate::variant::wgsl(key);
    assert!(wgsl.contains("var<workgroup> tile_in"));
    let module = naga::front::wgsl::parse_str(&wgsl).expect("wgsl_first_s2 parses");
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .expect("wgsl_first_s2 validates");
    for (name, src) in super::rife_wgsl::passes() {
        let m = naga::front::wgsl::parse_str(&src)
            .unwrap_or_else(|e| panic!("{name} wgsl parse: {e:?}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&m)
        .unwrap_or_else(|e| panic!("{name} wgsl validate: {e:?}"));
    }
}

#[test]
fn rife_color_matrix_mapping_and_hold_reduction_bounds() {
    use super::rife::ColorMatrix;
    assert_eq!(ColorMatrix::from_h273(1), ColorMatrix::Bt709);
    assert_eq!(ColorMatrix::from_h273(4), ColorMatrix::Fcc);
    assert_eq!(ColorMatrix::from_h273(5), ColorMatrix::Bt601);
    assert_eq!(ColorMatrix::from_h273(6), ColorMatrix::Bt601);
    assert_eq!(ColorMatrix::from_h273(7), ColorMatrix::Smpte240m);
    assert_eq!(ColorMatrix::from_h273(9), ColorMatrix::Bt2020);
    assert_eq!(ColorMatrix::from_h273(10), ColorMatrix::Bt2020);
    let hold = super::rife_wgsl::hold_wgsl();
    assert!(hold.contains("mean_part: array<vec4<f32>, 64>"));
    assert!(!hold.contains("mean_rows"));
    assert!(hold.contains("if (count == 0u)"));
    let colour = super::rife_wgsl::colour_wgsl();
    assert!(colour.contains("if (p.full == 0u)"));
    assert!(colour.contains("p.matrix == 1u"));
    let final_s = super::rife_wgsl::final_wgsl();
    assert!(final_s.contains("p.full == 0u"));
    assert!(final_s.contains("p.matrix == 1u"));
}

#[test]
fn parse_header_only_matches_full_parse_and_rejects_corrupted_weights() {
    let bytes = include_bytes!("../selftest/model.rpvnn");
    let hash = crate::sha256(bytes);
    let full = Model::parse(bytes, &hash).unwrap();
    let meta = Model::parse_header_only(bytes, &hash).unwrap();
    assert_eq!(meta.steps(), full.steps());
    assert_eq!(meta.layout_digest(), full.layout_digest());
    assert_eq!(meta.scale(), full.scale());
    assert_eq!(meta.input_channels(), full.input_channels());
    assert_eq!(meta.has_int8(), full.has_int8());

    let dir =
        std::env::temp_dir().join(format!("rpv-nn-hdr-{}-{}", std::process::id(), bytes.len()));
    let _ = std::fs::create_dir_all(&dir);
    let ok_path = dir.join("ok.rpvnn");
    std::fs::write(&ok_path, bytes).unwrap();
    let file_meta = Model::parse_header_only_file(&ok_path, &hash).unwrap();
    assert_eq!(file_meta, meta);

    let bad_path = dir.join("bad.rpvnn");
    let mut corrupt = bytes.to_vec();
    *corrupt.last_mut().unwrap() ^= 0xff;
    std::fs::write(&bad_path, &corrupt).unwrap();
    assert!(matches!(
        Model::parse_header_only_file(&bad_path, &hash),
        Err(Error::Sha256Mismatch)
    ));
    assert!(matches!(
        Model::parse_header_only(&corrupt, &hash),
        Err(Error::Sha256Mismatch)
    ));
    let trunc_path = dir.join("trunc.rpvnn");
    std::fs::write(&trunc_path, &bytes[..bytes.len() - 4]).unwrap();
    let bad_hash = crate::sha256(&bytes[..bytes.len() - 4]);
    assert!(Model::parse_header_only_file(&trunc_path, &bad_hash).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rife_wave1_passes_validate_and_internal_scale_and_phases_hold() {
    let passes = super::rife_wgsl::passes();
    assert_eq!(passes.len(), 36);
    for (name, src) in &passes {
        let m = naga::front::wgsl::parse_str(src)
            .unwrap_or_else(|e| panic!("{name} wgsl parse: {}", e.emit_to_string(src)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&m)
        .unwrap_or_else(|e| panic!("{name} wgsl validate: {e:?}"));
    }
    let fc = super::rife_wgsl::final_canvas_wgsl(true);
    let barrier_pos = fc.find("workgroupBarrier()").expect("barrier in final_canvas");
    let ret_pos = fc.find("if (!in_canvas) { return; }").expect("in_canvas return");
    assert!(
        ret_pos > barrier_pos,
        "letterbox/oob threads must stay alive past workgroupBarrier()"
    );
    let hold = super::rife_wgsl::hold_wgsl();
    assert!(hold.contains("hist_bin") && hold.contains("sigma_bg"));

    assert_eq!(super::rife::resolve_internal_scale([1920, 1080], 0).unwrap(), 1);
    assert_eq!(super::rife::resolve_internal_scale([1280, 720], 0).unwrap(), 1);
    assert_eq!(super::rife::resolve_internal_scale([2560, 1440], 0).unwrap(), 2);
    assert_eq!(super::rife::resolve_internal_scale([3840, 2160], 0).unwrap(), 2);
    assert_eq!(super::rife::resolve_internal_scale([3840, 2160], 1).unwrap(), 1);
    assert_eq!(super::rife::resolve_internal_scale([1280, 720], 2).unwrap(), 2);
    assert!(super::rife::resolve_internal_scale([1280, 720], 3).is_err());

    let (steps_full, push) = super::rife::step_list_full(0, 3, [2, 1, 1, 1, 4], true, true);
    let (steps_canvas, push_c) = super::rife::step_list_full(0, 3, [2, 1, 1, 1, 4], true, false);
    assert_eq!(push, push_c);
    assert_eq!(steps_full.len(), steps_canvas.len() + 1);
    assert_eq!(*steps_full.last().unwrap(), super::rife::Step::Pass(6));
    assert!(!steps_canvas.contains(&super::rife::Step::Pass(6)));
}
