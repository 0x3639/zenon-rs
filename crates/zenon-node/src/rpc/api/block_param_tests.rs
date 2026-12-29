use std::fmt::Write as _;
use std::time::{Duration, Instant};

use serde::Deserialize;
use zenon_common::encoding::hex::{decode_hex, encode_hex};

use super::*;

#[derive(Deserialize)]
struct Vectors {
    params: Vec<Vector>,
}

/// A parameter and what go-zenon-v1 reads from it: the block as protobuf, or the error.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Vector {
    param: String,
    param_hex: String,
    block: String,
    negative: bool,
    code: i32,
    message: String,
}

#[test]
fn parses_every_parameter_as_go_zenon_v1_does() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/vectors/rpc_v1_block_params.json"
    );
    let vectors: Vectors = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(vectors.params.len() > 1_000);
    let mut differing = Vec::new();
    for vector in &vectors.params {
        let raw = if vector.param_hex.is_empty() {
            vector.param.clone().into_bytes()
        } else {
            decode_hex(&vector.param_hex).unwrap()
        };
        let got = match parse_block_param(&raw) {
            Ok(mut block) => {
                // The Go parser returns the sign of the amount next to a block without one.
                let negative = block.amount.is_negative();
                if negative {
                    block.amount = WireInt::ZERO;
                }
                let proto = encode_hex(&block.serialize().unwrap());
                (proto, negative, 0, String::new())
            }
            Err(err) => (String::new(), false, err.code(), err.message()),
        };
        let want = (
            vector.block.clone(),
            vector.negative,
            vector.code,
            vector.message.clone(),
        );
        if got != want {
            let param = String::from_utf8_lossy(&raw);
            differing.push(format!("{param:.300}\n  got  {got:?}\n  want {want:?}"));
        }
    }
    assert!(
        differing.is_empty(),
        "{} of {} differ:\n{}",
        differing.len(),
        vectors.params.len(),
        differing[..differing.len().min(20)].join("\n")
    );
}

#[test]
fn only_arrays_named_descendant_blocks_count_as_lists() {
    let escaped = |name: &str| {
        let letters: String = name.bytes().map(|c| format!("\\u{c:04x}")).collect();
        format!(r#"{{"{letters}":[{{}}]}}"#)
    };
    for (raw, lists) in [
        (r#"{"descendantBlocks":[{"descendantBlocks":null},[1]]}"#, 1),
        (
            r#"{"descendantBlocks":[{"descendantBlocks":true},[{}]]}"#,
            1,
        ),
        (r#"{"descendantBlocks":[{"descendantBlocks":""},[{}]]}"#, 1),
        (r#"{"descendantBlocks":[{"descendantBlocks":{}},[{}]]}"#, 1),
        (r#"{"descendantBlocks":[{"descendantBlocks":[]},[{}]]}"#, 2),
        (r#"{"descendantBlocks":7,"data":[1]}"#, 0),
        (r#"{"DescendantBlock\u017f":[{}]}"#, 1),
        (&escaped("descendantBlocks"), 1),
        (&escaped("descendantBlocksx"), 0),
        (r#"{"escendantBlocks":[{}]}"#, 0),
    ] {
        assert_eq!(find_lists(raw.as_bytes()).len(), lists, "{raw}");
    }
}

const BUDGET_ERROR: &str = "invalid argument 0: descendantBlocks exceeds max total blocks 10000";
const DEPTH_ERROR: &str = "invalid argument 0: account block JSON invalid or exceeds max depth: \
                           jsonx: maximum JSON nesting depth exceeded";
/// One object for the root and two containers for each level below it.
const MAX_LEVELS: usize = (10_000 - 1) / 2;

fn parse(raw: &str) -> Result<AccountBlock, (i32, String)> {
    parse_block_param(raw.as_bytes()).map_err(|err| (err.code(), err.message()))
}

fn count_blocks(root: &AccountBlock) -> usize {
    let mut pending = vec![root];
    let mut count = 0;
    while let Some(block) = pending.pop() {
        pending.extend(block.descendant_blocks.iter());
        count += 1;
    }
    count
}

/// A chain of `levels` blocks around a leaf with `leaf_bytes` bytes of data.
fn deep(levels: usize, leaf_bytes: usize) -> String {
    let mut raw = String::new();
    for i in 1..=levels {
        write!(
            raw,
            r#"{{"version":1,"height":{i},"amount":"1","descendantBlocks":["#
        )
        .unwrap();
    }
    write!(
        raw,
        r#"{{"version":1,"data":"{}"}}"#,
        base64_of_z(leaf_bytes)
    )
    .unwrap();
    raw + &"]}".repeat(levels)
}

/// `Z` (0x5a) `count` times, in base64.
fn base64_of_z(count: usize) -> String {
    zenon_common::encoding::base64::encode_base64(&vec![b'Z'; count])
}

/// A root with `elements` as its descendants.
fn root_of(elements: &[String]) -> String {
    format!(
        r#"{{"version":1,"descendantBlocks":[{}]}}"#,
        elements.join(",")
    )
}

fn wide(siblings: usize) -> String {
    let leaves: Vec<_> = (1..=siblings)
        .map(|i| format!(r#"{{"height":{i}}}"#))
        .collect();
    root_of(&leaves)
}

/// `levels` blocks below the root, each after two leaves, and `extra` leaves below the deepest.
fn spine(levels: usize, extra: usize) -> String {
    let mut raw = r#"{"version":1"#.to_owned();
    raw += &r#","descendantBlocks":[{"height":1},{"height":2},{"version":2"#.repeat(levels);
    if extra > 0 {
        let leaves = vec![r#"{"height":3}"#; extra].join(",");
        write!(raw, r#","descendantBlocks":[{leaves}]"#).unwrap();
    }
    raw + "}" + &"]}".repeat(levels)
}

#[test]
fn the_root_and_its_descendants_share_a_budget_of_10000_blocks() {
    let refused = Err((-32602, BUDGET_ERROR.to_owned()));
    let count = |raw: String| parse(&raw).map(|block| count_blocks(&block));
    let levels = (MAX_BLOCKS - 1) / 3;
    assert_eq!(count(wide(MAX_BLOCKS - 1)), Ok(MAX_BLOCKS));
    assert_eq!(count(wide(MAX_BLOCKS)), refused);
    assert_eq!(count(spine(levels, 0)), Ok(MAX_BLOCKS));
    assert_eq!(count(spine(levels, 1)), refused);
    // Elements count whatever they are, before the first of them is read.
    assert_eq!(count(root_of(&vec!["0".to_owned(); 1 << 18])), refused);

    // A list is counted when it is reached: here after the first child's sibling.
    let oversized = root_of(&vec![r#"{"height":1}"#.to_owned(); MAX_BLOCKS + 1]);
    let with_sibling = |sibling: &str| root_of(&[oversized.clone(), sibling.to_owned()]);
    assert_eq!(
        count(with_sibling(r#"{"version":3,"hash":"zz"}"#)),
        Err((
            -32602,
            "invalid argument 0: types: invalid 64-character hex hash".to_owned()
        ))
    );
    assert_eq!(count(with_sibling(r#"{"version":3}"#)), refused);
}

#[test]
fn parses_the_deepest_chain_and_refuses_one_level_more() {
    let root = parse(&deep(MAX_LEVELS, 1 << 10)).unwrap();
    let mut block = &root;
    for level in 1..=MAX_LEVELS as u64 {
        assert_eq!((block.version, block.height), (1, level));
        assert_eq!(block.descendant_blocks.len(), 1);
        block = &block.descendant_blocks[0];
    }
    assert_eq!(block.data, vec![b'Z'; 1 << 10]);
    assert!(block.descendant_blocks.is_empty());
    assert_eq!(
        parse(&deep(MAX_LEVELS + 1, 0)).unwrap_err(),
        (-32602, DEPTH_ERROR.to_owned())
    );
}

#[test]
fn keeps_wide_trees_in_order() {
    const SIBLINGS: usize = 240;
    const LEVELS: usize = 40;
    let leaf = format!(r#"{{"version":2,"data":"{}"}}"#, base64_of_z(512));
    let chains: Vec<_> = (0..SIBLINGS)
        .map(|i| {
            format!(r#"{{"version":1,"height":{i},"descendantBlocks":["#).repeat(LEVELS)
                + &leaf
                + &"]}".repeat(LEVELS)
        })
        .collect();
    let root = parse(&root_of(&chains)).unwrap();
    assert_eq!(count_blocks(&root), 1 + SIBLINGS * (LEVELS + 1));
    assert_eq!(root.descendant_blocks.len(), SIBLINGS);
    for (i, chain) in root.descendant_blocks.iter().enumerate() {
        let mut block = chain;
        for _ in 0..LEVELS {
            assert_eq!((block.version, block.height), (1, i as u64));
            block = &block.descendant_blocks[0];
        }
        assert_eq!((block.version, block.data.len()), (2, 512));
    }
}

/// Bytes walked over to find where values end, while the blocks of `raw` are read.
fn skipped(raw: &str) -> usize {
    let tree = BlockTree::new(raw.as_bytes());
    tree.read(0).unwrap();
    tree.skipped.get()
}

#[test]
fn reading_the_blocks_walks_over_each_byte_once_at_most() {
    let data = "A".repeat(64);
    let sibling = format!(
        r#"{{"version":1,"data":"{data}","descendantBlocks":[{{"version":2,"data":"{data}"}}]}}"#
    );
    let paired = |levels: usize| {
        r#"{"version":1,"pairedAccountBlock":"#.repeat(levels) + "null" + &"}".repeat(levels)
    };
    for raw in [
        deep(1_000, 16 << 10),
        deep(MAX_LEVELS, 32 << 10),
        root_of(&vec![sibling.clone(); 250]),
        root_of(&vec![sibling; 4_000]),
        spine((MAX_BLOCKS - 1) / 3, 0),
        paired(4_000),
        root_of(&vec![paired(100); 50]),
    ] {
        let skipped = skipped(&raw);
        assert!(skipped <= raw.len(), "{skipped} of {} bytes", raw.len());
    }
}

/// The largest nesting a request body can carry has to be read in the time of the text, not of
/// its square (which took minutes at this size).
#[test]
fn nested_blocks_of_five_megabytes_are_read_in_linear_time() {
    let start = Instant::now();
    parse(&deep(4_900, 3 << 20)).unwrap();
    let level = format!(
        r#"{{"version":1,"data":"{}","pairedAccountBlock":"#,
        "A".repeat(500)
    );
    parse(&(level.repeat(9_000) + "null" + &"}".repeat(9_000))).unwrap();
    assert!(start.elapsed() < Duration::from_secs(20));
}
