// SPDX-License-Identifier: GPL-3.0-or-later

//! Stack permutation solver for Tulip's `perm` statement (spec §11).
//!
//! Uses deterministic bounded BFS over exact byte-level WST/RST suffix states
//! with working-area isolation guaranteed by construction. Ties are broken in
//! ascending Uxn opcode byte order.

use std::collections::{HashSet, VecDeque};

use crate::uxn::{Mode, Opcode};

/// Maximum search depth (number of emitted stack opcodes).
pub const DEFAULT_MAX_DEPTH: usize = 8;

/// Maximum number of visited states before aborting with a split hint.
pub const DEFAULT_MAX_STATES: usize = 500_000;

/// Maximum stack depth (in bytes) permitted during search to bound branching.
const MAX_TEMP_BYTES: usize = 12;

/// A single synthesized stack instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StackInstr {
    pub op: Opcode,
    pub mode: Mode,
}

impl StackInstr {
    pub fn byte(self) -> u8 {
        self.op.encode(self.mode).expect("perm uses stack opcodes")
    }

    pub fn format_tulip(self) -> String {
        self.op.format_with_mode(self.mode)
    }
}

/// Byte-level specification of a `perm` transformation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermQuery {
    pub in_wst: Vec<u8>,
    pub in_rst: Vec<u8>,
    pub out_wst: Vec<u8>,
    pub out_rst: Vec<u8>,
}

/// Outcome of running the permutation solver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermError {
    /// No valid sequence found within the search bounds.
    SearchLimitExceeded {
        max_depth: usize,
        max_states: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct State {
    wst: Vec<u8>,
    rst: Vec<u8>,
}

/// Precomputed list of allowed stack opcodes sorted by ascending opcode byte.
fn allowed_instructions(short_only: bool) -> Vec<StackInstr> {
    const OPS: [Opcode; 7] = [
        Opcode::Pop,
        Opcode::Nip,
        Opcode::Swp,
        Opcode::Rot,
        Opcode::Dup,
        Opcode::Ovr,
        Opcode::Sth,
    ];
    let mut out = Vec::with_capacity(OPS.len() * 8);
    let shorts: &[bool] = if short_only { &[true] } else { &[false, true] };
    for op in OPS {
        for &short in shorts {
            for keep in [false, true] {
                for ret in [false, true] {
                    out.push(StackInstr {
                        op,
                        mode: Mode { short, keep, ret },
                    });
                }
            }
        }
    }
    out.sort_by_key(|i| i.byte());
    out
}

/// Returns `true` if every stack starts/ends with an even number of bytes and
/// every output byte stays paired as an intact 16-bit `(even, odd)` item.
fn is_word_aligned(query: &PermQuery) -> bool {
    if query.in_wst.len() % 2 != 0
        || query.in_rst.len() % 2 != 0
        || query.out_wst.len() % 2 != 0
        || query.out_rst.len() % 2 != 0
    {
        return false;
    }
    let check_pairs = |slice: &[u8]| {
        slice
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| pair[0] % 2 == 0 && pair[1] == pair[0] + 1)
    };
    check_pairs(&query.in_wst)
        && check_pairs(&query.in_rst)
        && check_pairs(&query.out_wst)
        && check_pairs(&query.out_rst)
}

/// Returns `true` if `state` still contains at least one copy of every distinct
/// byte required by `goal` (sound pruning: no opcode can conjure deleted bytes).
fn preserves_required_bytes(state: &State, required: &[u8]) -> bool {
    required
        .iter()
        .all(|&b| state.wst.contains(&b) || state.rst.contains(&b))
}

/// Apply `instr` to `state`, enforcing working-area isolation.
/// Returns `None` if either stack lacks enough bytes or exceeds temp bounds.
fn apply_instr(state: &State, instr: StackInstr) -> Option<State> {
    let mut next = state.clone();
    let (src, dst) = if instr.mode.ret {
        (&mut next.rst, &mut next.wst)
    } else {
        (&mut next.wst, &mut next.rst)
    };
    let w = if instr.mode.short { 2usize } else { 1usize };
    let len = src.len();

    match instr.op {
        Opcode::Pop => {
            if len < w {
                return None;
            }
            if !instr.mode.keep {
                src.truncate(len - w);
            }
        }
        Opcode::Nip => {
            if len < 2 * w {
                return None;
            }
            if instr.mode.keep {
                // NIPk ( a b -- a b b )
                if src.len() + w > MAX_TEMP_BYTES {
                    return None;
                }
                let start = len - w;
                src.extend_from_within(start..len);
            } else {
                // NIP ( a b -- b )
                src.drain(len - 2 * w..len - w);
            }
        }
        Opcode::Swp => {
            if len < 2 * w {
                return None;
            }
            if instr.mode.keep {
                // SWPk ( a b -- a b b a )
                if src.len() + 2 * w > MAX_TEMP_BYTES {
                    return None;
                }
                let b_start = len - w;
                let a_start = len - 2 * w;
                src.extend_from_within(b_start..len);
                src.extend_from_within(a_start..b_start);
            } else {
                // SWP ( a b -- b a )
                let b: Vec<u8> = src.drain(len - w..len).collect();
                let insert_at = src.len() - w;
                src.splice(insert_at..insert_at, b);
            }
        }
        Opcode::Rot => {
            if len < 3 * w {
                return None;
            }
            if instr.mode.keep {
                // ROTk ( a b c -- a b c b c a )
                if src.len() + 3 * w > MAX_TEMP_BYTES {
                    return None;
                }
                let a_start = len - 3 * w;
                let b_start = len - 2 * w;
                src.extend_from_within(b_start..len);
                src.extend_from_within(a_start..b_start);
            } else {
                // ROT ( a b c -- b c a )
                let a: Vec<u8> = src.drain(len - 3 * w..len - 2 * w).collect();
                src.extend(a);
            }
        }
        Opcode::Dup => {
            if len < w || src.len() + w > MAX_TEMP_BYTES {
                return None;
            }
            // DUP / DUPk: same effect on stack for pure duplication?
            // Careful: in Uxn, DUPk pops a, pushes a, a, a! ( a -- a a a )
            if instr.mode.keep {
                if src.len() + 2 * w > MAX_TEMP_BYTES {
                    return None;
                }
                src.extend_from_within(len - w..len);
                src.extend_from_within(len - w..len);
            } else {
                src.extend_from_within(len - w..len);
            }
        }
        Opcode::Ovr => {
            if len < 2 * w {
                return None;
            }
            let a_start = len - 2 * w;
            let b_start = len - w;
            if instr.mode.keep {
                // OVRk ( a b -- a b a b a )
                if src.len() + 3 * w > MAX_TEMP_BYTES {
                    return None;
                }
                src.extend_from_within(a_start..len);
                src.extend_from_within(a_start..b_start);
            } else {
                // OVR ( a b -- a b a )
                if src.len() + w > MAX_TEMP_BYTES {
                    return None;
                }
                src.extend_from_within(a_start..b_start);
            }
        }
        Opcode::Sth => {
            if len < w || dst.len() + w > MAX_TEMP_BYTES {
                return None;
            }
            if instr.mode.keep {
                // STHk ( a -- a | a )
                dst.extend_from_slice(&src[len - w..len]);
            } else {
                // STH ( a -- | a )
                let moved = src.split_off(len - w);
                dst.extend(moved);
            }
        }
        _ => return None,
    }

    Some(next)
}

/// Solve a byte-level stack permutation using deterministic bounded BFS.
///
/// Guarantees a shortest sequence within the configured bounds, breaking ties
/// in ascending Uxn opcode byte order.
pub fn solve(query: &PermQuery) -> Result<Vec<StackInstr>, PermError> {
    solve_with_limits(query, DEFAULT_MAX_DEPTH, DEFAULT_MAX_STATES)
}

/// Like [`solve`], with explicit depth and visited-state bounds.
pub fn solve_with_limits(
    query: &PermQuery,
    max_depth: usize,
    max_states: usize,
) -> Result<Vec<StackInstr>, PermError> {
    let start = State {
        wst: query.in_wst.clone(),
        rst: query.in_rst.clone(),
    };
    let goal = State {
        wst: query.out_wst.clone(),
        rst: query.out_rst.clone(),
    };

    if start == goal {
        return Ok(Vec::new());
    }

    // Quick feasibility filter: every required output byte must exist in the input.
    let mut required: Vec<u8> = goal
        .wst
        .iter()
        .chain(goal.rst.iter())
        .copied()
        .collect();
    required.sort_unstable();
    required.dedup();
    if !preserves_required_bytes(&start, &required) {
        return Err(PermError::SearchLimitExceeded {
            max_depth,
            max_states,
        });
    }

    // Fast path for pure u16 permutations: search short-mode ops first (much
    // smaller branching factor), then fall back to the full byte-level space.
    if is_word_aligned(query)
        && let Ok(seq) = bfs_solve(&start, &goal, &required, true, max_depth, max_states)
    {
        return Ok(seq);
    }

    bfs_solve(&start, &goal, &required, false, max_depth, max_states)
}

fn bfs_solve(
    start: &State,
    goal: &State,
    required: &[u8],
    short_only: bool,
    max_depth: usize,
    max_states: usize,
) -> Result<Vec<StackInstr>, PermError> {
    let ops = allowed_instructions(short_only);

    // Parent-linked arena keeps memory usage compact and reconstruction linear.
    struct Node {
        state: State,
        parent: usize,
        instr: StackInstr,
        depth: usize,
    }

    let mut nodes: Vec<Node> = vec![Node {
        state: start.clone(),
        parent: usize::MAX,
        instr: StackInstr {
            op: Opcode::Pop,
            mode: Mode::NONE,
        },
        depth: 0,
    }];
    let mut visited: HashSet<State> = HashSet::new();
    visited.insert(start.clone());
    let mut queue: VecDeque<usize> = VecDeque::new();
    queue.push_back(0);

    while let Some(idx) = queue.pop_front() {
        let depth = nodes[idx].depth;
        if depth >= max_depth {
            continue;
        }
        let state = nodes[idx].state.clone();
        for &instr in &ops {
            let Some(next) = apply_instr(&state, instr) else {
                continue;
            };
            if next == state || !preserves_required_bytes(&next, required) {
                continue;
            }
            if next == *goal {
                let mut path = vec![instr];
                let mut cur = idx;
                while cur != 0 {
                    path.push(nodes[cur].instr);
                    cur = nodes[cur].parent;
                }
                path.reverse();
                return Ok(path);
            }
            if visited.len() >= max_states {
                return Err(PermError::SearchLimitExceeded {
                    max_depth,
                    max_states,
                });
            }
            if visited.insert(next.clone()) {
                let next_idx = nodes.len();
                nodes.push(Node {
                    state: next,
                    parent: idx,
                    instr,
                    depth: depth + 1,
                });
                queue.push_back(next_idx);
            }
        }
    }

    Err(PermError::SearchLimitExceeded {
        max_depth,
        max_states,
    })
}

/// Format a synthesized sequence as space-separated Tulip opcodes.
pub fn format_sequence(seq: &[StackInstr]) -> String {
    if seq.is_empty() {
        "(identity: 0 bytes)".to_string()
    } else {
        seq.iter()
            .map(|i| i.format_tulip())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Verify a candidate sequence produces the exact requested output state.
pub fn verify_sequence(query: &PermQuery, seq: &[StackInstr]) -> bool {
    let mut state = State {
        wst: query.in_wst.clone(),
        rst: query.in_rst.clone(),
    };
    for &instr in seq {
        let Some(next) = apply_instr(&state, instr) else {
            return false;
        };
        state = next;
    }
    state.wst == query.out_wst && state.rst == query.out_rst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solves_all_spec_examples() {
        // perm [a: u16, b: u16] -> [a, b, a, b]  => ovr.2 ovr.2
        let q1 = PermQuery {
            in_wst: vec![0, 1, 2, 3],
            in_rst: vec![],
            out_wst: vec![0, 1, 2, 3, 0, 1, 2, 3],
            out_rst: vec![],
        };
        let s1 = solve(&q1).unwrap();
        assert!(verify_sequence(&q1, &s1));
        assert_eq!(s1.len(), 2);

        // perm [x: u16, y: u16, w: u16, h: u16] -> [x, y, w, h, x, y]
        let q2 = PermQuery {
            in_wst: vec![0, 1, 2, 3, 4, 5, 6, 7],
            in_rst: vec![],
            out_wst: vec![0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3],
            out_rst: vec![],
        };
        let s2 = solve(&q2).unwrap();
        assert!(verify_sequence(&q2, &s2));
        assert!(s2.len() <= 6, "got {}: {}", s2.len(), format_sequence(&s2));

        // perm [a: u8, b: u16] -> [b, a] => rot
        let q3 = PermQuery {
            in_wst: vec![0, 1, 2],
            in_rst: vec![],
            out_wst: vec![1, 2, 0],
            out_rst: vec![],
        };
        let s3 = solve(&q3).unwrap();
        assert_eq!(format_sequence(&s3), "rot");

        // perm [a: u16, b: u8 | ] -> [a | b] => sth
        let q4 = PermQuery {
            in_wst: vec![0, 1, 2],
            in_rst: vec![],
            out_wst: vec![0, 1],
            out_rst: vec![2],
        };
        let s4 = solve(&q4).unwrap();
        assert_eq!(format_sequence(&s4), "sth");
    }

    #[test]
    fn identity_and_drop_work() {
        let id = PermQuery {
            in_wst: vec![0, 1],
            in_rst: vec![],
            out_wst: vec![0, 1],
            out_rst: vec![],
        };
        assert!(solve(&id).unwrap().is_empty());

        let drop = PermQuery {
            in_wst: vec![0, 1],
            in_rst: vec![],
            out_wst: vec![],
            out_rst: vec![],
        };
        let seq = solve(&drop).unwrap();
        assert_eq!(format_sequence(&seq), "pop.2");
    }

    #[test]
    fn deterministic_tie_breaking() {
        let q = PermQuery {
            in_wst: vec![0, 1, 2],
            in_rst: vec![],
            out_wst: vec![1, 2, 0],
            out_rst: vec![],
        };
        assert_eq!(solve(&q).unwrap(), solve(&q).unwrap());
    }
}
