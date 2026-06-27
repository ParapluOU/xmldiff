use crate::xml_data::{Decl, KeyValue, Object, Value, XmlData};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Debug, PartialEq)]
pub struct Element {
    pub tag: String,
    pub positon: usize,
}

impl From<KeyValue> for Element {
    fn from(kv: KeyValue) -> Self {
        Element {
            tag: kv.key,
            positon: kv.position,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Diff {
    Delete(Element),
    Create(Element),
    Update(Element),
}

pub fn diff_xml_data(xml1: XmlData, xml2: XmlData) -> Vec<Diff> {
    let mut result = compare_object(xml1.object, xml2.object);
    result.extend(compare_decl(xml1.decl, xml2.decl));
    result
}

fn compare_decl(decl1: Option<Decl>, decl2: Option<Decl>) -> Vec<Diff> {
    let element = Element {
        tag: String::from("Decl"),
        positon: 0,
    };
    match (decl1, decl2) {
        (None, None) => vec![],
        (None, Some(_)) => vec![Diff::Create(element)],
        (Some(_), None) => vec![Diff::Delete(element)],
        (Some(decl1), Some(decl2)) => {
            if decl1.encoding == decl2.encoding
                && decl1.standalone == decl2.standalone
                && decl1.version == decl2.version
            {
                vec![]
            } else {
                vec![Diff::Update(element)]
            }
        }
    }
}

// XmlData assures there is no duplicate key in Object.
pub fn compare_object(obj1: Object, obj2: Object) -> Vec<Diff> {
    let mut kvs1 = obj1.key_values;
    let mut kvs2 = obj2.key_values;
    kvs1.sort_by(|kv1, kv2| kv1.key.cmp(&kv2.key));
    kvs2.sort_by(|kv1, kv2| kv1.key.cmp(&kv2.key));

    let mut result = Vec::<Diff>::new();
    let mut kvs1 = kvs1.into_iter().peekable();
    let mut kvs2 = kvs2.into_iter().peekable();

    loop {
        let kv1 = kvs1.next();
        let kv2 = kvs2.next();
        match (kv1, kv2) {
            (None, None) => break,
            (None, Some(kv)) => result.push(Diff::Create(kv.into())),
            (Some(kv), None) => result.push(Diff::Delete(kv.into())),
            (Some(mut kv1), Some(mut kv2)) => loop {
                if kv1.key < kv2.key {
                    result.push(Diff::Delete(kv1.into()));
                    if let Some(v) = kvs1.next() {
                        kv1 = v;
                    } else {
                        result.push(Diff::Create(kv2.into()));
                        break;
                    }
                } else if kv1.key > kv2.key {
                    result.push(Diff::Create(kv2.into()));
                    if let Some(v) = kvs2.next() {
                        kv2 = v;
                    } else {
                        result.push(Diff::Delete(kv1.into()));
                        break;
                    }
                } else {
                    let v1 = *kv1.value;
                    let v2 = *kv2.value;
                    result.extend(compare_value(kv1.key, kv1.position, v1, v2));
                    break;
                }
            },
        }
    }
    return result;
}

fn compare_value(tag: String, pos1: usize, v1: Value, v2: Value) -> Vec<Diff> {
    match (v1, v2) {
        (Value::Element(obj1), Value::Element(obj2)) => compare_object(obj1, obj2),
        (Value::AttrOrText(v1), Value::AttrOrText(v2)) => {
            if v1 == v2 {
                vec![]
            } else {
                vec![Diff::Update(Element { tag, positon: pos1 })]
            }
        }
        (Value::Array(arr1), Value::Array(arr2)) => compare_array(tag, pos1, arr1, arr2),
        // A same-tag group degrades to a lone `Value::Element` when it has a
        // single member (see `merge_key_values`). An insertion/deletion that
        // grows or shrinks a group across the 1↔N boundary therefore shows up
        // as Element-vs-Array; align it the same way (one side is a 1-element
        // sequence) instead of collapsing to a blind `Update`.
        (Value::Array(arr1), Value::Element(obj2)) => compare_array(tag, pos1, arr1, vec![obj2]),
        (Value::Element(obj1), Value::Array(arr2)) => compare_array(tag, pos1, vec![obj1], arr2),
        _ => vec![Diff::Update(Element { tag, positon: pos1 })],
    }
}

// Upper bound on the LCS DP table size (cells). Above this, fall back to a
// single positional gap to avoid pathological memory/time. The real corpus
// keeps same-tag sibling groups well under ~2.5k, so this is only a paranoia
// backstop; ~16M u32 cells ≈ 64 MB.
const LCS_CELL_CAP: u64 = 16_000_000;

// ParapluOU fork — sibling-array alignment.
//
// `Value::Array` holds the same-tag sibling elements of one parent, in document
// order (see `merge_key_values`). The earlier fork compared the two arrays
// strictly by index:
//   * equal length  -> zip element-wise (strict positional recursion);
//   * unequal length -> a SINGLE `Update`, hiding every interior difference.
// Both are wrong when a sibling is genuinely inserted or deleted: the strict
// case mis-pairs every following sibling (a cascade of false `Update`s), and
// the unequal case collapses the whole group to one diff (undercount). A
// correct structural fix that adds a missing element therefore RAISES the diff
// count instead of lowering it (measured: the SystemMilestoneEnd boundary fix
// added +28k diffs purely from this mis-alignment).
//
// Fix: anchor the two sequences on their exactly-equal elements via a longest
// common subsequence, then pair the elements BETWEEN anchors positionally and
// recurse (so a coordinate-only change is still a single `Update`, exactly as
// before), with the unmatched remainder reported as `Delete`/`Create`. On the
// common path (no insertion/deletion) this reproduces the old positional
// behaviour byte-for-byte; it only diverges to re-align around real edits.
//
// Equality used for anchoring is an order-insensitive structural hash; it only
// drives the ALIGNMENT. Correctness of the reported diffs does not depend on it
// — every aligned pair (anchors included) is verified by a real `compare_object`
// recursion, so a hash collision can at worst pick a sub-optimal alignment, it
// can never report two unequal subtrees as equal.
fn compare_array(tag: String, pos: usize, arr1: Vec<Object>, arr2: Vec<Object>) -> Vec<Diff> {
    let n = arr1.len();
    let m = arr2.len();

    let pairs = if n == 0 || m == 0 || (n as u64) * (m as u64) > LCS_CELL_CAP {
        Vec::new()
    } else {
        let h1: Vec<u64> = arr1.iter().map(hash_object).collect();
        let h2: Vec<u64> = arr2.iter().map(hash_object).collect();
        lcs_pairs(&h1, &h2)
    };

    let mut result = Vec::<Diff>::new();
    let mut a1 = arr1.into_iter();
    let mut a2 = arr2.into_iter();
    // Consumed counts in arr1 / arr2 (== iterator positions).
    let mut ci = 0usize;
    let mut cj = 0usize;

    // Each anchor (ai, aj) is an exactly-matching pair; the trailing (n, m)
    // sentinel flushes the final gap. Anchors are strictly increasing in both
    // indices (LCS backtrack), so the gaps tile the arrays without overlap.
    for (ai, aj) in pairs.into_iter().chain(std::iter::once((n, m))) {
        let gap1 = ai - ci;
        let gap2 = aj - cj;
        let paired = gap1.min(gap2);
        // Pair the overlapping part of the gap positionally and recurse.
        for _ in 0..paired {
            let o1 = a1.next().unwrap();
            let o2 = a2.next().unwrap();
            result.extend(compare_object(o1, o2));
        }
        // Remainder of the gap is a genuine insertion / deletion.
        for _ in paired..gap1 {
            let _ = a1.next().unwrap();
            result.push(Diff::Delete(Element {
                tag: tag.clone(),
                positon: pos,
            }));
        }
        for _ in paired..gap2 {
            let _ = a2.next().unwrap();
            result.push(Diff::Create(Element {
                tag: tag.clone(),
                positon: pos,
            }));
        }
        // Consume the anchor pair itself (skip the (n, m) sentinel). Recurse to
        // confirm equality rather than trusting the hash.
        if ai < n && aj < m {
            let o1 = a1.next().unwrap();
            let o2 = a2.next().unwrap();
            result.extend(compare_object(o1, o2));
            ci = ai + 1;
            cj = aj + 1;
        } else {
            ci = ai;
            cj = aj;
        }
    }

    result
}

// Longest common subsequence of two hash sequences, returned as the matched
// index pairs (i in h1, j in h2), strictly increasing in both.
fn lcs_pairs(h1: &[u64], h2: &[u64]) -> Vec<(usize, usize)> {
    let n = h1.len();
    let m = h2.len();
    // dp[i][j] = LCS length of h1[i..] vs h2[j..].
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if h1[i] == h2[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if h1[i] == h2[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

// Structural hash of an Object. Order-insensitive across distinct keys (mirrors
// `compare_object`, which sorts by key) and order-sensitive within an Array
// (siblings are document-ordered). Two objects hash equal iff `compare_object`
// would report them identical (modulo astronomically-unlikely collisions).
fn hash_object(obj: &Object) -> u64 {
    let mut parts: Vec<u64> = obj.key_values.iter().map(hash_kv).collect();
    parts.sort_unstable();
    let mut h = DefaultHasher::new();
    for p in &parts {
        p.hash(&mut h);
    }
    h.finish()
}

fn hash_kv(kv: &KeyValue) -> u64 {
    let mut h = DefaultHasher::new();
    kv.key.hash(&mut h);
    hash_value(&kv.value).hash(&mut h);
    h.finish()
}

fn hash_value(v: &Value) -> u64 {
    let mut h = DefaultHasher::new();
    match v {
        Value::AttrOrText(s) => {
            0u8.hash(&mut h);
            s.hash(&mut h);
        }
        Value::Element(o) => {
            1u8.hash(&mut h);
            hash_object(o).hash(&mut h);
        }
        Value::Array(arr) => {
            2u8.hash(&mut h);
            for o in arr {
                hash_object(o).hash(&mut h);
            }
        }
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use crate::diff;
    use crate::Diff;

    fn counts(diffs: &[Diff]) -> (usize, usize, usize) {
        let mut c = (0, 0, 0); // (create, delete, update)
        for d in diffs {
            match d {
                Diff::Create(_) => c.0 += 1,
                Diff::Delete(_) => c.1 += 1,
                Diff::Update(_) => c.2 += 1,
            }
        }
        c
    }

    #[test]
    fn identical_siblings_no_diff() {
        let xml = "<r><g a=\"1\"/><g a=\"2\"/><g a=\"3\"/></r>";
        assert_eq!(diff(xml, xml).len(), 0);
    }

    #[test]
    fn elementwise_attr_change_is_one_update() {
        // Equal-length array, one sibling's attribute changed -> exactly one
        // Update (the alignment must reproduce the old positional behaviour).
        let a = "<r><g a=\"1\"/><g a=\"2\"/><g a=\"3\"/></r>";
        let b = "<r><g a=\"1\"/><g a=\"9\"/><g a=\"3\"/></r>";
        let d = diff(a, b);
        assert_eq!(counts(&d), (0, 0, 1), "diffs: {:?}", d);
    }

    #[test]
    fn middle_insertion_does_not_cascade() {
        // Equal length (4 vs 4): first dropped, last added. Strict positional
        // zip would mis-pair all four -> 4 Updates. Alignment must anchor on the
        // shared a=2,3,4 and report exactly one Delete + one Create.
        let a = "<r><g a=\"1\"/><g a=\"2\"/><g a=\"3\"/><g a=\"4\"/></r>";
        let b = "<r><g a=\"2\"/><g a=\"3\"/><g a=\"4\"/><g a=\"5\"/></r>";
        let d = diff(a, b);
        assert_eq!(counts(&d), (1, 1, 0), "diffs: {:?}", d);
    }

    #[test]
    fn pure_insertion_is_one_create() {
        let a = "<r><g a=\"1\"/><g a=\"2\"/><g a=\"3\"/></r>";
        let b = "<r><g a=\"1\"/><g a=\"x\"/><g a=\"2\"/><g a=\"3\"/></r>";
        let d = diff(a, b);
        assert_eq!(counts(&d), (1, 0, 0), "diffs: {:?}", d);
    }

    #[test]
    fn pure_deletion_is_one_delete() {
        let a = "<r><g a=\"1\"/><g a=\"2\"/><g a=\"3\"/></r>";
        let b = "<r><g a=\"1\"/><g a=\"3\"/></r>";
        let d = diff(a, b);
        assert_eq!(counts(&d), (0, 1, 0), "diffs: {:?}", d);
    }

    #[test]
    fn unequal_length_surfaces_hidden_change() {
        // One <g> deleted AND the surviving <g>'s child path differs. The old
        // unequal-length arm collapsed this to a single Update, hiding the path
        // change; alignment must surface BOTH (1 Delete + 1 Update).
        let a = "<r><g><path d=\"A\"/></g><g><path d=\"B\"/></g></r>";
        let b = "<r><g><path d=\"A2\"/></g></r>";
        let d = diff(a, b);
        assert_eq!(counts(&d), (0, 1, 1), "diffs: {:?}", d);
    }

    #[test]
    fn nested_coordinate_change_detected() {
        let a = "<r><g><path d=\"M0 0\"/></g><g><path d=\"M1 1\"/></g></r>";
        let b = "<r><g><path d=\"M0 0\"/></g><g><path d=\"M2 2\"/></g></r>";
        let d = diff(a, b);
        assert_eq!(counts(&d), (0, 0, 1), "diffs: {:?}", d);
    }
}
