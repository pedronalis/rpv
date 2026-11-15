use crate::sha256::sha256;
use crate::{Error, Model, NN_BUDGET, Op};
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

const SHADER_SOURCES: [(&str, &str, &[u8]); 5] = [
    (
        "conv",
        include_str!("shaders/conv.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-conv.spv")),
    ),
    (
        "shuffle",
        include_str!("shaders/shuffle.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-shuffle.spv")),
    ),
    (
        "unshuffle",
        include_str!("shaders/unshuffle.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-unshuffle.spv")),
    ),
    (
        "elementwise",
        include_str!("shaders/elementwise.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-elementwise.spv")),
    ),
    (
        "concat",
        include_str!("shaders/concat.wgsl"),
        include_bytes!(concat!(env!("OUT_DIR"), "/nn-concat.spv")),
    ),
];

#[test]
fn every_shader_compiles_and_its_spirv_validates() {
    let dir = std::path::PathBuf::from(env!("OUT_DIR"));
    for (name, source, spv) in SHADER_SOURCES {
        let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{name}: {e}"));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(
            spv.len() % 4 == 0 && spv[..4] == 0x0723_0203u32.to_le_bytes(),
            "{name}: header"
        );
        // The Vulkan rules of the reference validator, when it is installed.
        if let Ok(out) = std::process::Command::new("spirv-val")
            .args(["--target-env", "vulkan1.1"])
            .arg(dir.join(format!("nn-{name}.spv")))
            .output()
        {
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
    let (blob, offsets) = super::pack::weight_blob(&m).unwrap();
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
            assert_eq!(
                &blob[off[0] as usize..off[0] as usize + packed.len()],
                &packed[..]
            );
        }
    }
}
