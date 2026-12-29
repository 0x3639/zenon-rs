//! The attacks of the hostile peer of phase 6, what go-zenon-v1 does in each of them, and the
//! judgement of what a node did.
//!
//! That both nodes do the same is not enough: they also do the same when an attack never gets to
//! the code it is made for. So each attack names what the node has to say, whether it ends the
//! session, and why it refuses what it was given. The names of files and functions in the comments
//! are those of go-zenon-v1.

use std::collections::BTreeSet;

use zenon_abi::definition::PlasmaVariables;
use zenon_common::encoding::hex::encode_hex;
use zenon_common::math::WireInt;
use zenon_common::types::{Hash, HashHeight};
use zenon_nom::{
    decode_detailed_momentums, encode_account_blocks, encode_detailed_momentum,
    encode_detailed_momentums, AccountBlock, DetailedMomentum, Momentum, MomentumContent, Nonce,
    BLOCK_TYPE_CONTRACT_SEND, DYNAMIC_PLASMA_MOMENTUM_VERSION,
};
use zenon_pow::DynamicPlasma;
use zenon_protocol::{
    decode_hash_list, encode_hash_list, GetBlockHashesData, GetBlockHashesFromNumberData,
    StatusData, BLOCKS_MSG, BLOCK_HASHES_MSG, GET_BLOCKS_MSG, GET_BLOCK_HASHES_FROM_NUMBER_MSG,
    GET_BLOCK_HASHES_MSG, NEW_BLOCK_HASHES_MSG, NEW_BLOCK_MSG, STATUS_MSG, TX_MSG,
};
use zenon_store::Patch;
use zenon_wallet::KeyPair;

use crate::cluster::{NodeImpl, CHAIN_ID};
use crate::shim::Result;

/// `ProtocolVersion`.
pub const VERSION: u32 = 61;
/// `MaxHashFetch`: hashes in one answer, and hashes that a node reads of one message.
const MAX_HASHES: u64 = 512;
/// `MaxBlocksResponse`: momentums in one answer, and hashes in one question of the fetcher.
const MAX_BLOCKS: usize = 128;
/// `FetcherMaxAnnouncesPerPeer`.
const MAX_ANNOUNCED: usize = 256;
/// `SoftResponseLimit`: the momentum with which an answer gets larger than this is its last one.
const SOFT_LIMIT: usize = 2 * 1024 * 1024;
/// `MaxSideChainRollback`.
const MAX_ROLLBACK: u64 = 30;

/// A code and its payload.
pub type Message = (u64, Vec<u8>);

/// The chain at the moment of an attack.
pub struct Chain {
    /// The hash of every momentum, genesis first.
    pub hashes: Vec<Hash>,
}

impl Chain {
    pub fn height(&self) -> u64 {
        self.hashes.len() as u64
    }

    pub fn at(&self, height: u64) -> Hash {
        self.hashes[height as usize - 1]
    }

    pub fn head(&self) -> Hash {
        self.at(self.height())
    }

    /// The status of a node that has this chain.
    pub fn status(&self) -> StatusData {
        StatusData {
            protocol_version: VERSION,
            network_id: CHAIN_ID as u32,
            td: self.height(),
            current_block: self.head(),
            genesis_block: self.at(1),
        }
    }

    /// `CollectBlockHashesBackward`: the last one is that of `height`.
    fn backward(&self, height: u64, amount: u64) -> Vec<Hash> {
        let low = height.saturating_sub(amount.min(MAX_HASHES));
        self.hashes[low as usize..height as usize].to_vec()
    }

    /// `CollectBlockHashesFromNumber`: the first one is the newest. One from 0 on means the end of
    /// the chain.
    fn hashes_from(&self, number: u64, amount: u64) -> Vec<Hash> {
        let amount = amount.min(MAX_HASHES);
        let (first, last) = if (number, amount) == (0, 1) {
            let first = self.height().saturating_sub(MAX_HASHES) + 1;
            (first, self.height())
        } else if amount == 0 {
            return Vec::new();
        } else {
            let last = number.saturating_add(amount - 1);
            (number.max(1), last.min(self.height()))
        };
        (first..=last).rev().map(|k| self.at(k)).collect()
    }
}

/// How the session begins.
#[derive(Clone, Default)]
pub enum First {
    /// With the status of a node that has the chain.
    #[default]
    Honest,
    /// With this head instead.
    Claims(Hash, u64),
    /// With this message.
    Raw(u64, Vec<u8>),
    /// Not at all.
    Nothing,
}

/// What the peer answers to the questions of the node.
#[derive(Clone, Default)]
pub enum Offers {
    #[default]
    Nothing,
    /// Always the same payload, to a question for hashes and to one for momentums.
    Always(Option<Vec<u8>>, Option<Vec<u8>>),
    /// What an honest peer with this chain would: the hashes at the heights asked for, and of these
    /// momentums those asked for.
    Chain(Vec<Hash>, Vec<DetailedMomentum>),
}

impl Offers {
    /// The answer to a message of the node, if it is a question and there is one.
    pub fn answer(&self, code: u64, payload: &[u8]) -> Option<Message> {
        match (self, code) {
            (Self::Always(hashes, _), GET_BLOCK_HASHES_FROM_NUMBER_MSG) => {
                hashes.clone().map(|p| (BLOCK_HASHES_MSG, p))
            }
            (Self::Always(_, blocks), GET_BLOCKS_MSG) => blocks.clone().map(|p| (BLOCKS_MSG, p)),
            (Self::Chain(hashes, _), GET_BLOCK_HASHES_FROM_NUMBER_MSG) => {
                // What cannot be read is no question. The judgement shows it.
                let asked = GetBlockHashesFromNumberData::rlp_decode(payload).ok()?;
                let chain = Chain {
                    hashes: hashes.clone(),
                };
                let found = chain.hashes_from(asked.number, asked.amount);
                Some((BLOCK_HASHES_MSG, encode_hash_list(&found)))
            }
            (Self::Chain(_, momentums), GET_BLOCKS_MSG) => {
                let asked = decode_hash_list(payload, MAX_HASHES as usize).ok()?;
                let found: Vec<_> = asked
                    .iter()
                    .filter_map(|h| momentums.iter().find(|d| d.momentum.hash == *h))
                    .cloned()
                    .collect();
                let raw = encode_detailed_momentums(&found).expect("momentums that were encoded");
                Some((BLOCKS_MSG, raw))
            }
            _ => None,
        }
    }
}

/// A message that the node has to send.
#[derive(Clone, Debug)]
pub enum Said {
    /// Exactly this one.
    Message(u64, Vec<u8>),
    /// `Blocks` with these momentums, in this order.
    Blocks(Vec<Hash>),
    /// `Blocks` with the first of these, as many as go into one answer.
    AsManyAsFit(Vec<Hash>),
}

impl Said {
    fn is(&self, (code, payload): &Message) -> std::result::Result<(), String> {
        match self {
            Self::Message(c, p) => {
                if (c, p) != (code, payload) {
                    return Err(format!("not {}", shown(*c, p)));
                }
            }
            Self::Blocks(_) | Self::AsManyAsFit(_) if *code != BLOCKS_MSG => {
                return Err("not Blocks".into());
            }
            Self::Blocks(want) => {
                let got = decode_detailed_momentums(payload).map_err(|e| e.to_string())?;
                if !got.iter().map(|d| d.momentum.hash).eq(want.iter().copied()) {
                    return Err(format!("{} momentums, not {want:?}", got.len()));
                }
            }
            Self::AsManyAsFit(asked) => as_many_as_fit(asked, payload)?,
        }
        Ok(())
    }
}

/// `BuildBlocksResponse`: the momentums follow the question, and the answer ends with the last of
/// them, the 128th, or the one with which it gets larger than 2 MiB.
fn as_many_as_fit(asked: &[Hash], payload: &[u8]) -> std::result::Result<(), String> {
    let got = decode_detailed_momentums(payload).map_err(|e| e.to_string())?;
    let same = got.iter().zip(asked).all(|(d, h)| d.momentum.hash == *h);
    let Some(last) = got.last().filter(|_| same && got.len() <= asked.len()) else {
        return Err(format!("{} momentums that were not asked for", got.len()));
    };
    let sizes = [&got[..], std::slice::from_ref(last)].map(|some| {
        encode_detailed_momentums(some).map_or(0, |raw| raw.len() - list_header(raw[0]))
    });
    let [all, last] = sizes;
    let full = all > SOFT_LIMIT && all - last <= SOFT_LIMIT;
    let most = asked.len().min(MAX_BLOCKS);
    let ends_right = match got.len() {
        n if n == most => all - last <= SOFT_LIMIT,
        n => n < most && full,
    };
    if ends_right {
        Ok(())
    } else {
        Err(format!(
            "{} momentums of {all} bytes, where {} were asked for",
            got.len(),
            asked.len()
        ))
    }
}

/// The length of the header of an RLP list with this first byte.
fn list_header(first: u8) -> usize {
    1 + usize::from(first.saturating_sub(0xF7))
}

/// Something that the node does or does not, by the moment and not by its kind.
#[derive(Clone, Debug)]
pub enum Race {
    /// The peer has shown that it has a longer chain (`SetHead`), and is refused for the same thing.
    /// `syncLoop`, which looks around every 250 ms, asks it this question if it comes first.
    Question(Message),
    /// `exchangeStatus` sends and reads at the same time. It ends the session at once for what it
    /// has read, and its own status is lost if that comes first.
    Status,
}

/// What go-zenon-v1 does in the session.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    /// Its messages after its status.
    pub said: Vec<Said>,
    /// Whether it ends the session.
    pub ends: bool,
    /// What it says in its log about this peer, as [`verdicts`] writes it.
    pub verdicts: Vec<String>,
    /// The momentum has an account block and another changes hash, and its producer does not have the
    /// slot. go-zenon-v1 executes the block before it asks who made the momentum, and our node does
    /// not (section 35 of the test ledger). So each names the other fault, and only for such a
    /// momentum it may.
    pub both_faults: bool,
    pub race: Option<Race>,
    /// Account blocks that it has afterwards, or has not.
    pub blocks: Vec<(Hash, bool)>,
}

impl Wanted {
    /// What a node of this kind says in its log.
    fn verdicts_of(&self, kind: NodeImpl) -> Vec<String> {
        let of_ours = |v: &String| match v.split_once(": ") {
            Some((refused, OTHER_CHANGES)) => format!("{refused}: {NOT_ELECTED}"),
            _ => v.clone(),
        };
        match kind {
            NodeImpl::Rust if self.both_faults => self.verdicts.iter().map(of_ours).collect(),
            _ => self.verdicts.clone(),
        }
    }
}

/// One session of the hostile peer.
#[derive(Clone, Default)]
pub struct Attack {
    pub name: String,
    /// What another peer does in a session of its own just before.
    pub before: Option<Box<Attack>>,
    pub first: First,
    /// What comes after the status.
    pub send: Vec<Message>,
    pub offers: Offers,
    /// The peer claims a higher chain. The node asks one such peer at a time, and what it does with
    /// a momentum depends on whether it syncs just now: no other session may run next to this one.
    pub alone: bool,
    /// The node goes on looking for the momentum when the peer has gone, until its chain is as long.
    /// Until then it asks no other peer.
    pub leaves_a_sync: bool,
    /// Only against this one of the targets.
    pub target: Option<usize>,
    pub wanted: Wanted,
}

/// How a session stood in the end.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum End {
    /// The node still answered.
    Open,
    /// It was not ended, but the node did not answer the last question.
    Silent,
    Ended,
    /// The node did not take the connection or the protocol.
    NoSession,
}

/// What a node did in a session.
#[derive(Clone, Debug)]
pub struct Course {
    /// How the node calls the peer in its log: the first 16 digits of its identity.
    pub peer: String,
    /// The session of [`Attack::before`].
    pub before: Option<Box<Course>>,
    pub status: Option<Vec<u8>>,
    /// Its messages after its status, without the news of the live chain.
    pub said: Vec<Message>,
    pub end: End,
    /// Momentums and account blocks that it told of by itself.
    pub news: BTreeSet<News>,
    /// What it says in its log about this peer.
    pub verdicts: Vec<String>,
}

/// What a node tells its peers of by itself.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum News {
    Momentum(Hash),
    Block(Hash),
}

/// Name of a message for the report.
fn code_name(code: u64) -> String {
    match code {
        STATUS_MSG => "Status".into(),
        NEW_BLOCK_HASHES_MSG => "NewBlockHashes".into(),
        TX_MSG => "Tx".into(),
        GET_BLOCK_HASHES_MSG => "GetBlockHashes".into(),
        BLOCK_HASHES_MSG => "BlockHashes".into(),
        GET_BLOCKS_MSG => "GetBlocks".into(),
        BLOCKS_MSG => "Blocks".into(),
        NEW_BLOCK_MSG => "NewBlock".into(),
        GET_BLOCK_HASHES_FROM_NUMBER_MSG => "GetBlockHashesFromNumber".into(),
        other => format!("code {other}"),
    }
}

fn shown(code: u64, payload: &[u8]) -> String {
    let mut text = format!("{} of {} bytes", code_name(code), payload.len());
    if payload.len() <= 140 {
        text += &format!(" {}", encode_hex(payload));
    } else {
        text += &format!(" sha3 {}", Hash::new(payload));
    }
    text
}

impl Course {
    /// A session that ends in this way, and nothing else yet.
    pub fn new(peer: String, end: End) -> Self {
        Self {
            peer,
            before: None,
            status: None,
            said: Vec::new(),
            end,
            news: BTreeSet::new(),
            verdicts: Vec::new(),
        }
    }

    /// Takes what `log` says about the peer, and about the one before it. False: the log says less
    /// than `attack` wants.
    pub fn read_log(&mut self, attack: &Attack, log: &str) -> bool {
        self.verdicts = verdicts(log, &self.peer);
        let before = match (&mut self.before, &attack.before) {
            (Some(course), Some(attack)) => course.read_log(attack, log),
            _ => true,
        };
        before && self.verdicts.len() >= attack.wanted.verdicts.len()
    }

    /// What the node said, without what the moment decides.
    fn said_without(&self, race: Option<&Race>) -> Vec<&Message> {
        let mut said: Vec<_> = self.said.iter().collect();
        if let Some(Race::Question(q)) = race {
            if let Some(i) = said.iter().position(|m| *m == q) {
                said.remove(i);
            }
        }
        said
    }

    /// For the report.
    pub fn shown(&self) -> String {
        let said: Vec<_> = self.said.iter().map(|(c, p)| shown(*c, p)).collect();
        let status = match &self.status {
            None => "no status".to_owned(),
            Some(raw) => shown(STATUS_MSG, raw),
        };
        let before = match &self.before {
            None => String::new(),
            Some(before) => format!("(before it: {}) ", before.shown()),
        };
        format!(
            "{before}{status}; [{}]; {:?}; log: {:?}",
            said.join(", "),
            self.end,
            self.verdicts
        )
    }
}

/// Everything in which `course` of a node of this kind is not what go-zenon-v1 does, but for
/// [`Wanted::both_faults`]. `status` is that of the chain.
pub fn judge(attack: &Attack, status: &[u8], kind: NodeImpl, course: &Course) -> Vec<String> {
    let wanted = &attack.wanted;
    let mut wrong = Vec::new();
    match (&attack.before, &course.before) {
        (Some(attack), Some(course)) => {
            let before = judge(attack, status, kind, course);
            wrong.extend(
                before
                    .iter()
                    .map(|w| format!("in the session before it: {w}")),
            );
        }
        (Some(_), None) => wrong.push("there was no session before it".into()),
        (None, _) => {}
    }
    match &course.status {
        Some(raw) if raw == status => {}
        Some(raw) => wrong.push(format!(
            "its {} is not that of its chain, {}",
            shown(STATUS_MSG, raw),
            encode_hex(status)
        )),
        None if matches!(wanted.race, Some(Race::Status)) => {}
        None => wrong.push("it sent no status".into()),
    }
    let said = course.said_without(wanted.race.as_ref());
    for (i, message) in said.iter().enumerate() {
        match wanted.said.get(i).map(|w| w.is(message)) {
            Some(Ok(())) => {}
            Some(Err(e)) => wrong.push(format!("{} is {e}", shown(message.0, &message.1))),
            None => wrong.push(format!("{} is too much", shown(message.0, &message.1))),
        }
    }
    for missing in wanted.said.iter().skip(said.len()) {
        wrong.push(match missing {
            Said::Message(c, p) => format!("it did not send {}", shown(*c, p)),
            Said::Blocks(_) | Said::AsManyAsFit(_) => "it did not send Blocks".into(),
        });
    }
    let end = if wanted.ends { End::Ended } else { End::Open };
    if course.end != end {
        wrong.push(format!("the end is {:?}, not {end:?}", course.end));
    }
    let verdicts = wanted.verdicts_of(kind);
    if course.verdicts != verdicts {
        wrong.push(format!("it logs {:?}, not {verdicts:?}", course.verdicts));
    }
    wrong
}

/// Whether two nodes said the same bytes, but for what the moment decides.
pub fn same_bytes(attack: &Attack, a: &Course, b: &Course) -> bool {
    let race = attack.wanted.race.as_ref();
    a.said_without(race) == b.said_without(race)
}

/// The value of `key="..."` or `key=...` in a line of a log.
fn field(line: &str, key: &str) -> Option<String> {
    let start = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[start..];
    let Some(quoted) = rest.strip_prefix('"') else {
        return rest.split(' ').next().map(ToOwned::to_owned);
    };
    let mut value = String::new();
    let mut chars = quoted.chars();
    loop {
        match chars.next()? {
            '"' => return Some(value),
            '\\' => value.push(chars.next()?),
            c => value.push(c),
        }
    }
}

/// The verdict on a momentum in the form of [`verdicts`], for which the node blames the peer.
pub fn refused(hash: Hash, reason: &str) -> String {
    format!("refused {hash}: {reason}")
}

/// The same for one that the peer had not been asked for: it may only have passed it on, so the node
/// blames nobody. Our node logs only the first digits of the hash.
fn not_blamed(hash: Hash, reason: &str) -> String {
    format!("not imported {}: {reason}", &hash.to_string()[..8])
}

const OTHER_CHANGES: &str = "momentum changes-hash is different than the one computed";
const OTHER_HASH: &str = "momentum hash is different than the one computed";
const NOT_ELECTED: &str = "momentum producer is invalid";
const TIME_OF_PARENT: &str = "momentum timestamp is lower than previous timestamp";
const IN_THE_FUTURE: &str = "momentum timestamp is in the future (more than 10 seconds)";
/// The same, but the pillar that has the slot made the momentum (`ErrMomentumEarly`). This and the next
/// one are no verdicts, and each kind of node goes on with words of its own.
const EARLY: &str = "momentum is ahead of the local clock";
/// The session was over because the peer had served such a momentum.
const ENDED_FOR_EARLY: &str = "sync ended: momentum is ahead of the local clock";
/// The momentum does not lie on the head (`ErrBatchMisplaced`).
const MISPLACED: &str = "side-chain rollback depth exceeds allowed reorg bound or unknown ancestor";
/// The same in the words of our node.
const MISPLACED_OF_OURS: &str = "can't link momentums to insert";
/// What a node says when it is given a momentum that it has refused before.
const REFUSED_BEFORE: &str =
    "protocol: candidate momentum batch contains previously rejected momentum";
pub const FORGED: &str = "delivered a forged momentum";
pub const NO_NEW_HASHES: &str = "returned no new hashes";

/// What `log` says about the peer whose node id begins with `peer`. Both kinds of nodes give the
/// reason of go-zenon-v1 word for word, but not in the same line, and our node has words of its own
/// for a momentum that it has refused before.
pub fn verdicts(log: &str, peer: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in log.lines().filter(|l| l.contains(peer)) {
        let Some(msg) = field(line, "msg") else {
            continue;
        };
        match msg.as_str() {
            "momentum batch rejected" => {
                let [hash, err] = ["hash", "err"].map(|k| field(line, k).unwrap_or_default());
                found.push(format!("refused {hash}: {err}"));
            }
            "quarantining peer after rejected side-chain" => {
                let reason = field(line, "reason").unwrap_or_default();
                match rejected(&reason) {
                    // The line before has said it.
                    Some((_, OTHER_HASH)) if found.last().is_some_and(|v| v == FORGED) => {}
                    Some((hash, reason)) => found.push(format!("refused {hash}: {reason}")),
                    None => found.push(format!("quarantined: {reason}")),
                }
            }
            "relayed momentum not imported" => {
                let hash = field(line, "hash").unwrap_or_default();
                // The first is what go-zenon-v1 calls it.
                let err = field(line, "err").or_else(|| field(line, "reason"));
                let err = err.unwrap_or_default();
                let reason = match rejected(&err) {
                    Some((_, reason)) => reason,
                    None if err.contains(EARLY) => EARLY,
                    None if err.contains(MISPLACED) || err.starts_with(MISPLACED_OF_OURS) => {
                        MISPLACED
                    }
                    None => &err,
                };
                let digits = hash.get(..8).unwrap_or(&hash);
                found.push(format!("not imported {digits}: {reason}"));
            }
            "peer quarantined" => {
                let reason = field(line, "reason").unwrap_or_default();
                found.push(format!("quarantined: {reason}"));
            }
            "sync peer delivered a forged momentum" => found.push(FORGED.into()),
            // The first is what go-zenon-v1 says. Any other reason has a line of its own.
            "sync session ended with error" | "sync session ended early" => {
                let err = field(line, "err").or_else(|| field(line, "reason"));
                if err.is_some_and(|err| err.contains(EARLY)) {
                    found.push(ENDED_FOR_EARLY.into());
                }
            }
            "sync origin returned no new hashes" => found.push(NO_NEW_HASHES.into()),
            _ => {}
        }
    }
    found
}

/// The hash and the reason in the text of `SideChainRejected` of go-zenon-v1, or of our node.
fn rejected(text: &str) -> Option<(&str, &str)> {
    if let Some(rest) = text.strip_prefix("protocol: side-chain rejected from peer ") {
        return rest.split_once(" (")?.1.split_once("): ");
    }
    // The second form is for what the hash of the momentum does not cover.
    let forms = [
        ("side-chain momentum HashHeight { hash: ", " } rejected: "),
        ("uncommitted body error at HashHeight { hash: ", " }: "),
    ];
    let (hash, reason) = forms.iter().find_map(|(start, end)| {
        let (hash, rest) = text.strip_prefix(start)?.split_once(", height: ")?;
        Some((hash, rest.split_once(end)?.1))
    })?;
    let reason = match reason {
        "side-chain momentum was already rejected" => REFUSED_BEFORE,
        other => other,
    };
    Some((hash, reason))
}

/// What the attacks are made of.
pub struct Material {
    pub chain: Chain,
    /// The headers of the last three momentums, the oldest first.
    pub last: [Momentum; 3],
    pub variables: PlasmaVariables,
    /// The key that made the head.
    pub producer_of_head: KeyPair,
    /// The keys of the pillars that have the two slots after that of the head, and that of a pillar
    /// that has neither.
    pub elected: KeyPair,
    pub elected_later: KeyPair,
    pub not_elected: KeyPair,
    /// The key of nobody who may make a momentum.
    pub user: KeyPair,
    /// A block that waits in both nodes, with what its execution has added.
    pub waiting: AccountBlock,
    /// A block of `user` that a node takes.
    pub good_block: AccountBlock,
}

/// An empty momentum on `parent` that is right in everything but its producer. One without account
/// blocks changes nothing.
fn child(parent: &Momentum, variables: &PlasmaVariables, time: u64) -> Momentum {
    on_parent(parent, variables, time, &[])
}

/// The momentum on `parent` with this one account block, without its changes hash.
fn child_with(
    parent: &Momentum,
    variables: &PlasmaVariables,
    time: u64,
    block: &AccountBlock,
) -> Momentum {
    on_parent(parent, variables, time, std::slice::from_ref(block))
}

fn on_parent(
    parent: &Momentum,
    variables: &PlasmaVariables,
    time: u64,
    blocks: &[AccountBlock],
) -> Momentum {
    let (next_fusion_price, next_work_price) = if parent.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION
    {
        let prices = DynamicPlasma::new(parent, *variables);
        let used = prices.compute_total_base_plasma(blocks.iter());
        (
            prices.next_fusion_price(used.fusion),
            prices.next_work_price(used.pow),
        )
    } else {
        (0, 0)
    };
    Momentum {
        version: parent.version,
        chain_identifier: CHAIN_ID,
        previous_hash: parent.hash,
        height: parent.height + 1,
        timestamp_unix: time,
        content: MomentumContent::new(blocks),
        changes_hash: Patch::new().hash(),
        next_fusion_price,
        next_work_price,
        ..Momentum::default()
    }
}

fn signed(mut m: Momentum, key: &KeyPair) -> DetailedMomentum {
    m.hash = m.compute_hash();
    m.public_key = key.public.to_vec();
    m.signature = key.sign(m.hash.bytes()).to_vec();
    DetailedMomentum {
        momentum: m,
        account_blocks: Vec::new(),
    }
}

fn hashes_back(hash: Hash, amount: u64) -> Message {
    (
        GET_BLOCK_HASHES_MSG,
        GetBlockHashesData { hash, amount }.rlp_encode(),
    )
}

fn hashes_from(number: u64, amount: u64) -> Message {
    (
        GET_BLOCK_HASHES_FROM_NUMBER_MSG,
        GetBlockHashesFromNumberData { number, amount }.rlp_encode(),
    )
}

/// The question for the momentums with these hashes.
fn blocks_of(hashes: &[Hash]) -> Message {
    (GET_BLOCKS_MSG, encode_hash_list(hashes))
}

/// The question at the end of a session that was not ended, and its answer. They show that the node
/// has handled everything before.
pub fn last_question(chain: &Chain) -> [Message; 2] {
    [
        hashes_back(chain.head(), 1),
        (BLOCK_HASHES_MSG, encode_hash_list(&[chain.head()])),
    ]
}

fn asks((code, payload): Message) -> Said {
    Said::Message(code, payload)
}

/// A hash that no node has, another one for each `n`.
fn unknown(n: u64) -> Hash {
    Hash::new(&[&b"nobody has this"[..], &n.to_be_bytes()].concat())
}

/// All attacks, made for the chain as it stands.
pub fn attacks(material: &Material) -> Result<Vec<Attack>> {
    let mut all = Vec::new();
    status_attacks(&material.chain, &mut all);
    questions(&material.chain, &mut all);
    wrong_payloads(&mut all);
    wrong_momentums(material, &mut all)?;
    announcements(&material.chain, &mut all);
    side_chains(material, &mut all);
    account_blocks(material, &mut all)?;
    let names: BTreeSet<_> = all.iter().map(|a| a.name.as_str()).collect();
    if names.len() != all.len() {
        bail!("two attacks have the same name");
    }
    Ok(all)
}

fn attack(name: impl Into<String>, send: Vec<Message>, wanted: Wanted) -> Attack {
    Attack {
        name: name.into(),
        send,
        wanted,
        ..Attack::default()
    }
}

fn ended() -> Wanted {
    Wanted {
        ends: true,
        ..Wanted::default()
    }
}

/// The node says this and goes on.
fn says(said: Vec<Said>) -> Wanted {
    Wanted {
        said,
        ..Wanted::default()
    }
}

/// The first message. `exchangeStatus` compares version, network and genesis.
fn status_attacks(chain: &Chain, all: &mut Vec<Attack>) {
    let good = chain.status().rlp_encode();
    let changed = |change: &dyn Fn(&mut StatusData)| {
        let mut s = chain.status();
        change(&mut s);
        s.rlp_encode()
    };
    // The same five fields and a sixth: the length is one byte behind 0xF8.
    let mut six = good.clone();
    assert_eq!(six[0], 0xF8, "a status of 56 to 255 bytes");
    six[1] += 1;
    six.push(0x01);

    all.push(attack("status: honest", vec![], Wanted::default()));
    all.push(Attack {
        first: First::Nothing,
        ..attack("status: none", vec![], ended())
    });
    for (name, status) in [
        (
            "an unknown head of the same height",
            changed(&|s| s.current_block = unknown(0)),
        ),
        ("height 0", changed(&|s| s.td = 0)),
    ] {
        all.push(Attack {
            first: First::Raw(STATUS_MSG, status),
            ..attack(format!("status: {name}"), vec![], Wanted::default())
        });
    }
    for (name, code, payload) in [
        (
            "version 60",
            STATUS_MSG,
            changed(&|s| s.protocol_version = 60),
        ),
        (
            "version 62",
            STATUS_MSG,
            changed(&|s| s.protocol_version = 62),
        ),
        ("network 1", STATUS_MSG, changed(&|s| s.network_id = 1)),
        (
            "another genesis",
            STATUS_MSG,
            changed(&|s| s.genesis_block = unknown(0)),
        ),
        ("empty", STATUS_MSG, Vec::new()),
        ("an empty list", STATUS_MSG, vec![0xC0]),
        ("cut off", STATUS_MSG, good[..good.len() - 1].to_vec()),
        ("a byte too many", STATUS_MSG, [&good[..], &[0]].concat()),
        ("a sixth field", STATUS_MSG, six),
        ("another message first", TX_MSG, vec![0xC0]),
    ] {
        all.push(Attack {
            first: First::Raw(code, payload),
            ..attack(
                format!("status: {name}"),
                vec![],
                Wanted {
                    race: Some(Race::Status),
                    ..ended()
                },
            )
        });
    }
    all.push(attack("status: twice", vec![(STATUS_MSG, good)], ended()));
}

/// The questions of a peer that syncs.
fn questions(chain: &Chain, all: &mut Vec<Attack>) {
    let h = chain.height();
    let hashes = |found: Vec<Hash>| Said::Message(BLOCK_HASHES_MSG, encode_hash_list(&found));
    for (name, height, amount) in [
        ("1 of the head", h, 1),
        ("3 of the head", h, 3),
        ("0", h, 0),
        ("513 from the middle", h / 2, 513),
        ("2^64-1 from the middle", h / 2, u64::MAX),
        ("of genesis", 1, 5),
    ] {
        all.push(attack(
            format!("hashes back: {name}"),
            vec![hashes_back(chain.at(height), amount)],
            says(vec![hashes(chain.backward(height, amount))]),
        ));
    }
    all.push(attack(
        "hashes back: of an unknown one",
        vec![hashes_back(unknown(0), 5)],
        says(vec![hashes(vec![])]),
    ));
    for (name, number, amount) in [
        ("1", 1, 1),
        ("0, one", 0, 1),
        ("0, five", 0, 5),
        ("7, sixteen", 7, 16),
        ("none", 7, 0),
        ("the head, ten", h, 10),
        ("the middle, all", h / 2, u64::MAX),
        ("far above the head", h + 1_000, 10),
        ("2^64-1", u64::MAX, u64::MAX),
    ] {
        all.push(attack(
            format!("hashes from: {name}"),
            vec![hashes_from(number, amount)],
            says(vec![hashes(chain.hashes_from(number, amount))]),
        ));
    }
    let head = chain.head();
    for (name, asked, found) in [
        ("genesis", vec![chain.at(1)], vec![chain.at(1)]),
        // `BuildBlocksResponse` ends with genesis.
        (
            "genesis and the next one",
            vec![chain.at(1), chain.at(2)],
            vec![chain.at(1)],
        ),
        ("the head", vec![head], vec![head]),
        ("none", vec![], vec![]),
        ("an unknown one", vec![unknown(0)], vec![]),
        (
            "an unknown one between two",
            vec![head, unknown(0), chain.at(2)],
            vec![head, chain.at(2)],
        ),
        ("256 times the same", vec![head; 256], vec![head]),
        ("257 times the same", vec![head; 257], vec![head]),
        ("1024 times the same", vec![head; 1024], vec![head]),
    ] {
        all.push(attack(
            format!("blocks: {name}"),
            vec![blocks_of(&asked)],
            says(vec![Said::Blocks(found)]),
        ));
    }
    let many = &chain.hashes[1..chain.hashes.len().min(257)];
    all.push(attack(
        "blocks: as many as one may ask for",
        vec![blocks_of(many)],
        says(vec![Said::AsManyAsFit(many.to_vec())]),
    ));
}

/// Every message with a payload that is none of its kind, and codes that are none.
fn wrong_payloads(all: &mut Vec<Attack>) {
    for code in STATUS_MSG + 1..=GET_BLOCK_HASHES_FROM_NUMBER_MSG {
        let name = code_name(code);
        for (what, payload) in [
            ("nothing", Vec::new()),
            ("a string", vec![0x83, 1, 2, 3]),
            ("a list that is cut off", vec![0xF8, 0x05, 0x84, 0x08, 0xFF]),
            (
                "a list of short strings",
                vec![0xC4, 0x83, 0xFF, 0xFF, 0xFF],
            ),
            ("a list in a list", vec![0xC2, 0xC1, 0xC0]),
            ("a list and a byte", vec![0xC0, 0x00]),
        ] {
            all.push(attack(
                format!("{name}: {what}"),
                vec![(code, payload)],
                ended(),
            ));
        }
        let of_nothing = match code {
            GET_BLOCKS_MSG => says(vec![Said::Blocks(vec![])]),
            NEW_BLOCK_HASHES_MSG | TX_MSG | BLOCK_HASHES_MSG | BLOCKS_MSG => Wanted::default(),
            _ => ended(),
        };
        all.push(attack(
            format!("{name}: an empty list"),
            vec![(code, vec![0xC0])],
            of_nothing,
        ));
    }
    for code in [9, 15, 25, 100] {
        all.push(attack(
            format!("code {code}"),
            vec![(code, vec![0xC0])],
            ended(),
        ));
    }
    all.push(attack(
        "Tx: 10 MiB of zeros",
        vec![(TX_MSG, vec![0; 10 * 1024 * 1024])],
        ended(),
    ));
}

/// A wrong momentum on the head, with the reason for which `VerifyMomentum`, `ApplyMomentum` or
/// `VerifySeal` refuses it.
struct WrongChild {
    name: String,
    momentum: DetailedMomentum,
    reason: String,
}

/// Momentums on the head that are wrong in one thing. All are of the pillar that has the slot, but for
/// those whose producer is the fault. The last one is wrong in two things.
///
/// A node remembers some of them by their hash. `n`: the first of three numbers for [`unknown`] that
/// no other attack has. The hash covers neither the key nor the signature, so those that are wrong in
/// nothing else have the hash of the good momentum, which nobody may remember.
fn wrong_children(material: &Material, n: u64) -> Vec<WrongChild> {
    let head = &material.last[2];
    // The next slot. It is less than 10 s away, so this is not in the future.
    let good = || child(head, &material.variables, head.timestamp_unix + 10);
    let with = |change: &dyn Fn(&mut Momentum)| {
        let mut m = good();
        change(&mut m);
        signed(m, &material.elected)
    };
    let mut all: Vec<(String, DetailedMomentum, String)> = Vec::new();
    for len in [0usize, 1, 31, 33, 64] {
        let mut d = with(&|_| ());
        d.momentum.public_key = vec![0xAA; len];
        let reason = if len == 0 {
            "momentum publicKey is missing"
        } else {
            "momentum signature is invalid"
        };
        all.push((format!("a public key of {len} bytes"), d, reason.to_owned()));
    }
    for len in [0usize, 63, 64, 65] {
        let mut d = with(&|_| ());
        d.momentum.signature = vec![0xBB; len];
        let reason = if len == 0 {
            "momentum signature is missing"
        } else {
            "momentum signature is invalid"
        };
        all.push((format!("a signature of {len} bytes"), d, reason.to_owned()));
    }
    let mut add = |name: &str, d: DetailedMomentum, reason: &str| {
        all.push((name.to_owned(), d, reason.to_owned()));
    };
    add(
        OTHER_CHANGES_HASH,
        with(&|m| m.changes_hash = unknown(n)),
        OTHER_CHANGES,
    );
    add(
        VERSION_0,
        with(&|m| m.version = 0),
        "momentum version is missing",
    );
    add(
        "version 3",
        with(&|m| m.version = 3),
        "momentum version is invalid",
    );
    add(
        "chain 1",
        with(&|m| m.chain_identifier = 1),
        &format!(
            "account-block chain-identifier mismatch (belongs to another chain) - expected {CHAIN_ID} but received 1"
        ),
    );
    add(
        NO_TIME,
        with(&|m| m.timestamp_unix = 0),
        "momentum timestamp is missing",
    );
    add(
        "the time of its parent",
        with(&|m| m.timestamp_unix = head.timestamp_unix),
        TIME_OF_PARENT,
    );
    add(
        "a time in an hour",
        with(&|m| m.timestamp_unix = head.timestamp_unix + 3_600),
        IN_THE_FUTURE,
    );
    add(
        "data",
        with(&|m| m.data = vec![1, 2, 3]),
        "momentum data must be zero",
    );
    if head.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION {
        let (fusion, work) = (good().next_fusion_price, good().next_work_price);
        add(
            "another fusion price",
            with(&|m| m.next_fusion_price = fusion + 1),
            &format!(
                "have {fusion}, want {}: mismatch in momentum fusion price",
                fusion + 1
            ),
        );
        add(
            "another work price",
            with(&|m| m.next_work_price = work + 1),
            &format!(
                "have {work}, want {}: mismatch in momentum work price",
                work + 1
            ),
        );
        add(
            "a price of 0",
            with(&|m| m.next_work_price = 0),
            "momentum minimum value is invalid",
        );
    }
    let mut other_hash = with(&|_| ());
    other_hash.momentum.hash = unknown(n + 1);
    add(ANOTHER_HASH, other_hash, OTHER_HASH);
    add(
        "a producer that is none",
        signed(good(), &material.user),
        NOT_ELECTED,
    );
    add(
        "a producer whose slot it is not",
        signed(good(), &material.not_elected),
        NOT_ELECTED,
    );
    add(
        BOTH_FAULTS,
        with_other_changes(material, n + 2, &material.not_elected),
        OTHER_CHANGES,
    );
    all.into_iter()
        .map(|(name, momentum, reason)| WrongChild {
            name,
            momentum,
            reason,
        })
        .collect()
}

const OTHER_CHANGES_HASH: &str = "another changes hash";
const ANOTHER_HASH: &str = "another hash";
const VERSION_0: &str = "version 0";
const NO_TIME: &str = "no time";
/// The name of the attacks that are wrong in two things.
const BOTH_FAULTS: &str = "another changes hash and a producer whose slot it is not";
/// In the name of those that need [`Material::waiting`].
pub const WITH_BLOCK: &str = ", with an account block";

/// An empty momentum on the head with the changes hash `unknown(n)`.
fn with_other_changes(material: &Material, n: u64, key: &KeyPair) -> DetailedMomentum {
    let head = &material.last[2];
    let mut m = child(head, &material.variables, head.timestamp_unix + 10);
    m.changes_hash = unknown(n);
    signed(m, key)
}

/// Wrong momentums in a `NewBlock`, as the head of a longer chain, and as the answer to the question
/// that follows an announcement.
///
/// The peer has to answer for those that it was asked for. One in a `NewBlock` it may only have passed on,
/// as go-zenon does before it looks at them: it keeps its session, and if the momentum is wrong, the node
/// asks it for the one that it has at this height (`relayFailed`).
fn wrong_momentums(material: &Material, all: &mut Vec<Attack>) -> Result<()> {
    let chain = &material.chain;
    let h = chain.height();
    let encoded = |d: &DetailedMomentum| {
        encode_detailed_momentum(d).map_err(|e| anyhow!("encode a wrong momentum: {e}"))
    };
    let refuses = |said: Vec<Said>, verdict: String| Wanted {
        said,
        ends: true,
        verdicts: vec![verdict],
        ..Wanted::default()
    };
    let question = || asks(hashes_from(h + 1, 1));
    let pushed = |name: String, d: &DetailedMomentum, reason: &str| {
        Ok::<_, crate::shim::Error>(Attack {
            alone: true,
            ..attack(
                format!("NewBlock: {name}"),
                vec![(NEW_BLOCK_MSG, encoded(d)?)],
                Wanted {
                    verdicts: vec![not_blamed(d.momentum.hash, reason)],
                    ..says(vec![question()])
                },
            )
        })
    };
    let served = |name: String, d: &DetailedMomentum, reason: &str| {
        let hash = d.momentum.hash;
        let answer = encode_detailed_momentums(std::slice::from_ref(d))
            .map_err(|e| anyhow!("encode a wrong momentum: {e}"))?;
        Ok::<_, crate::shim::Error>(Attack {
            // No answer to the question that may come: an empty one would be a reason of its own.
            offers: Offers::Always(None, Some(answer)),
            alone: true,
            ..attack(
                format!("announced: {name}"),
                vec![(NEW_BLOCK_HASHES_MSG, encode_hash_list(&[hash]))],
                Wanted {
                    race: Some(Race::Question(hashes_from(h + 1, 1))),
                    ..refuses(vec![asks(blocks_of(&[hash]))], refused(hash, reason))
                },
            )
        })
    };
    // As the head of a longer chain, which the peer has if it is asked.
    let with = |d: &DetailedMomentum| {
        let mut longer = chain.hashes.clone();
        longer.push(d.momentum.hash);
        Offers::Chain(longer, vec![d.clone()])
    };
    let asked_for = |hash: Hash| vec![question(), asks(blocks_of(&[hash]))];
    let head = &material.last[2];
    for c in wrong_children(material, 100) {
        // What shows who made it comes before the rest (`verifySigned`), so some that are wrong in two
        // ways are refused for the other one.
        let priced = head.version >= DYNAMIC_PLASMA_MOMENTUM_VERSION;
        let reason = match c.name.as_str() {
            BOTH_FAULTS => NOT_ELECTED,
            NO_TIME => TIME_OF_PARENT,
            // It has prices, which its hash does not cover.
            VERSION_0 if priced => "momentum data must be zero",
            _ => &c.reason,
        };
        all.push(pushed(c.name.clone(), &c.momentum, reason)?);
        // Then it is asked for it, and has to answer for it.
        if c.name == "a signature of 63 bytes" {
            let hash = c.momentum.momentum.hash;
            let mut again = pushed(format!("{}, sent again", c.name), &c.momentum, reason)?;
            again.offers = with(&c.momentum);
            again.wanted.ends = true;
            again.wanted.said = asked_for(hash);
            again.wanted.verdicts.push(refused(hash, reason));
            all.push(again);
        }
        // It does not have one, which is no fault either. The node asks once more after a second.
        if c.name == "a signature of 64 bytes" {
            let mut none = pushed(format!("{}, and no other one", c.name), &c.momentum, reason)?;
            none.offers = Offers::Always(Some(vec![0xC0]), None);
            none.wanted.said = vec![question(), question()];
            all.push(none);
        }
    }

    // One that a node refuses for what its hash covers is not looked at again, whatever else is wrong
    // with it, and whoever sent it. The hash does not cover what the account blocks do, so one with
    // blocks is, and it does not cover who made the momentum.
    let with_block = |n: u64, key: &KeyPair| {
        let time = head.timestamp_unix + 10;
        let mut m = child_with(head, &material.variables, time, &material.waiting);
        m.changes_hash = unknown(n);
        DetailedMomentum {
            account_blocks: vec![material.waiting.clone()],
            ..signed(m, key)
        }
    };
    let (elected, not_elected) = (&material.elected, &material.not_elected);
    let after = |before: Attack, attack: Attack| Attack {
        before: Some(Box::new(before)),
        name: format!("{}, refused before", attack.name),
        ..attack
    };
    let with_block_name = |name: &str| format!("{name}{WITH_BLOCK}");
    let changes_with_block = with_block_name(OTHER_CHANGES_HASH);
    let both_with_block = with_block_name(BOTH_FAULTS);
    // What it says of one that is passed on, of the same one again, and of one that it asks for then.
    for (name, first, again, when_asked, d) in [
        (
            OTHER_CHANGES_HASH,
            OTHER_CHANGES,
            REFUSED_BEFORE,
            REFUSED_BEFORE,
            [130, 137].map(|n| with_other_changes(material, n, elected)),
        ),
        (
            BOTH_FAULTS,
            NOT_ELECTED,
            NOT_ELECTED,
            OTHER_CHANGES,
            [131, 138].map(|n| with_other_changes(material, n, not_elected)),
        ),
        (
            &changes_with_block,
            OTHER_CHANGES,
            OTHER_CHANGES,
            OTHER_CHANGES,
            [132, 139].map(|n| with_block(n, elected)),
        ),
    ] {
        let pushed = |d, reason| pushed(name.to_owned(), d, reason);
        all.push(after(pushed(&d[0], first)?, pushed(&d[0], again)?));
        let asked = served(name.to_owned(), &d[1], when_asked)?;
        all.push(after(pushed(&d[1], first)?, asked));
    }
    let [d, other] = [133, 140].map(|n| with_block(n, elected));
    all.push(pushed(changes_with_block.clone(), &d, OTHER_CHANGES)?);
    all.push(served(changes_with_block.clone(), &other, OTHER_CHANGES)?);
    let [d, other] = [134, 141].map(|n| with_block(n, not_elected));
    all.push(pushed(both_with_block.clone(), &d, NOT_ELECTED)?);
    let mut both = served(both_with_block, &other, OTHER_CHANGES)?;
    both.wanted.both_faults = true;
    all.push(both);

    // One of the slot after the next. If the pillar that has the slot made it, it is only early here:
    // nobody is at fault, and the node does not ask for another one.
    let ahead = child(head, &material.variables, head.timestamp_unix + 20);
    let early = signed(ahead.clone(), &material.elected_later);
    let hash = early.momentum.hash;
    let name = "one that is early";
    let mut passed_on = pushed(name.to_owned(), &early, EARLY)?;
    passed_on.wanted.said.clear();
    all.push(passed_on);
    // It is asked for the same one again, now as a peer to sync with, and passed over after that.
    let mut answer = served(name.to_owned(), &early, EARLY)?;
    answer.offers = with(&early);
    let wanted = |said| Wanted {
        verdicts: vec![ENDED_FOR_EARLY.into()],
        ..says(said)
    };
    answer.wanted = wanted([vec![asks(blocks_of(&[hash]))], asked_for(hash)].concat());
    all.push(answer);
    let claims = |name: &str, d: &DetailedMomentum, wanted: Wanted| Attack {
        first: First::Claims(d.momentum.hash, h + 1),
        offers: with(d),
        alone: true,
        ..attack(format!("sync: {name}"), vec![], wanted)
    };
    all.push(claims(name, &early, wanted(asked_for(hash))));
    let forged = signed(ahead, not_elected);
    let name = "one that is early, of another producer";
    all.push(pushed(name.to_owned(), &forged, NOT_ELECTED)?);
    all.push(served(name.to_owned(), &forged, IN_THE_FUTURE)?);
    let wanted = refuses(asked_for(hash), refused(hash, IN_THE_FUTURE));
    all.push(claims(name, &forged, wanted));
    // No clock will ever show this time, and it lies between two slots, which are nobody's.
    let distant = head.timestamp_unix + (1 << 63) / 10 * 10 + 1;
    let distant = signed(child(head, &material.variables, distant), &material.elected);
    let hash = distant.momentum.hash;
    let name = "one of the distant future";
    all.push(pushed(name.to_owned(), &distant, IN_THE_FUTURE)?);
    all.push(served(name.to_owned(), &distant, IN_THE_FUTURE)?);
    let wanted = refuses(asked_for(hash), refused(hash, IN_THE_FUTURE));
    all.push(claims(name, &distant, wanted));

    // What does not lie on the head is no error. The node asks for what lies between. The peer has the
    // parent of what it passed on, but not surely the momentum itself. The first one is not even
    // queued, because the peer has more than the node.
    for (name, height, previous, asked, verdict) in [
        ("another height", h + 5, chain.head(), 4, None),
        ("an unknown parent", h + 1, unknown(136), 1, Some(MISPLACED)),
    ] {
        let mut m = child(head, &material.variables, head.timestamp_unix + 10);
        m.height = height;
        m.previous_hash = previous;
        let d = signed(m, &material.elected);
        let mut attack = pushed(name.to_owned(), &d, verdict.unwrap_or_default())?;
        attack.wanted.said = vec![asks(hashes_from(h + 1, asked))];
        if verdict.is_none() {
            attack.wanted.verdicts.clear();
        }
        all.push(attack);
    }

    // Not every one of them again on the other two ways.
    let some = |n: u64| {
        let mut children = wrong_children(material, n);
        children.retain(|c| {
            [
                "a public key of 31 bytes",
                "a signature of 63 bytes",
                OTHER_CHANGES_HASH,
                ANOTHER_HASH,
                "a producer that is none",
                "a producer whose slot it is not",
                BOTH_FAULTS,
            ]
            .contains(&c.name.as_str())
        });
        children
    };
    for c in some(110) {
        let hash = c.momentum.momentum.hash;
        // The downloader looks at the hash before anything else.
        let verdict = if c.name == ANOTHER_HASH {
            FORGED.to_owned()
        } else {
            refused(hash, &c.reason)
        };
        let wanted = refuses(asked_for(hash), verdict);
        all.push(claims(&c.name, &c.momentum, wanted));
    }
    for c in some(120) {
        all.push(served(c.name, &c.momentum, &c.reason)?);
    }
    all.push(attack(
        "Blocks: one that nobody asked for",
        vec![(
            BLOCKS_MSG,
            encode_detailed_momentums(&[with_other_changes(material, 135, &material.elected)])
                .map_err(|e| anyhow!("encode a wrong momentum: {e}"))?,
        )],
        Wanted::default(),
    ));
    Ok(())
}

/// Announcements, and peers that claim a longer chain and then have none.
fn announcements(chain: &Chain, all: &mut Vec<Attack>) {
    let h = chain.height();
    let announced = |name: &str, hashes: &[Hash], said: Vec<Said>| {
        attack(
            format!("announced: {name}"),
            vec![(NEW_BLOCK_HASHES_MSG, encode_hash_list(hashes))],
            says(said),
        )
    };
    // A node asks one peer at a time for a hash: each attack has hashes of its own.
    all.push(announced(
        "an unknown one, no answer",
        &[unknown(20)],
        vec![asks(blocks_of(&[unknown(20)]))],
    ));
    all.push(Attack {
        offers: Offers::Always(None, Some(vec![0xC0])),
        ..announced(
            "an unknown one, an empty answer",
            &[unknown(21)],
            vec![asks(blocks_of(&[unknown(21)]))],
        )
    });
    all.push(announced(
        "513 times the same",
        &[unknown(22); 513],
        vec![asks(blocks_of(&[unknown(22)]))],
    ));
    let many: Vec<Hash> = (0..513).map(|n| unknown(1_000 + n)).collect();
    all.push(announced(
        "513 different ones",
        &many,
        many[..MAX_ANNOUNCED]
            .chunks(MAX_BLOCKS)
            .map(|c| asks(blocks_of(c)))
            .collect(),
    ));
    all.push(announced(
        "known ones",
        &[chain.head(), chain.at(2)],
        vec![],
    ));

    let claims = |name: &str, n: u64, height: u64, offers: Offers, wanted: Wanted| Attack {
        first: First::Claims(unknown(n), height),
        offers,
        alone: true,
        ..attack(format!("sync: {name}"), vec![], wanted)
    };
    let question = || asks(hashes_from(h + 1, 1));
    let nothing_new = || Wanted {
        said: vec![question()],
        ends: true,
        verdicts: vec![NO_NEW_HASHES.into()],
        ..Wanted::default()
    };
    all.push(claims(
        "no answer",
        30,
        h + 50,
        Offers::Nothing,
        says(vec![asks(hashes_from(h + 1, 50))]),
    ));
    all.push(claims(
        "an empty answer",
        31,
        h + 1,
        Offers::Always(Some(vec![0xC0]), None),
        nothing_new(),
    ));
    // A node takes the last hashes of a list that is too long, which are the oldest.
    all.push(claims(
        "a known hash behind the new one",
        32,
        h + 1,
        Offers::Always(Some(encode_hash_list(&[unknown(32), chain.head()])), None),
        nothing_new(),
    ));
    all.push(Attack {
        leaves_a_sync: true,
        ..claims(
            "a hash and no momentum",
            33,
            h + 1,
            Offers::Always(Some(encode_hash_list(&[unknown(33)])), Some(vec![0xC0])),
            says(vec![question(), asks(blocks_of(&[unknown(33)]))]),
        )
    });
}

/// Side chains of three from two below the head. A node sees that the first momentum it was given
/// does not lie on its head, goes back as far as it may roll back, and asks for the rest.
fn side_chains(material: &Material, all: &mut Vec<Attack>) {
    let chain = &material.chain;
    let h = chain.height();
    let [fork, _, head] = &material.last;
    let vars = &material.variables;
    // The first one lies in the slot of the head, so the producer of the head may make it. This makes
    // it another one than that of the chain at its height, which has the slot before.
    let first = child(fork, vars, head.timestamp_unix);
    let on = |parent: &DetailedMomentum, time: u64, n: u64| {
        let mut m = child(&parent.momentum, vars, time);
        m.changes_hash = unknown(n);
        m
    };
    for (name, first_by, second_by, n, refused_at, reason) in [
        // `prevalidateSideChainLocked` finds it before anything is rolled back.
        (
            "that begins with a wrong producer",
            &material.user,
            &material.elected,
            40,
            0,
            NOT_ELECTED,
        ),
        // Two momentums are rolled back, the first is imported, and the second is refused. The node
        // takes back its own two.
        (
            "whose second one has another changes hash",
            &material.producer_of_head,
            &material.elected,
            42,
            1,
            OTHER_CHANGES,
        ),
        (
            "whose second one has another changes hash and a producer whose slot it is not",
            &material.producer_of_head,
            &material.not_elected,
            44,
            1,
            OTHER_CHANGES,
        ),
    ] {
        let one = signed(first.clone(), first_by);
        let two = signed(on(&one, head.timestamp_unix + 10, n), second_by);
        // Nobody gets as far as this one.
        let three = on(&two, head.timestamp_unix + 20, n + 1);
        let three = signed(three, &material.elected);
        let side = vec![one, two, three];
        let hashes: Vec<Hash> = side.iter().map(|d| d.momentum.hash).collect();
        let longer = [&chain.hashes[..h as usize - 2], &hashes].concat();
        let back = if h > MAX_ROLLBACK {
            h - MAX_ROLLBACK + 1
        } else {
            2
        };
        all.push(Attack {
            first: First::Claims(hashes[2], h + 1),
            offers: Offers::Chain(longer, side),
            alone: true,
            ..attack(
                format!("sync: a side chain {name}"),
                vec![],
                Wanted {
                    said: vec![
                        asks(hashes_from(h + 1, 1)),
                        asks(blocks_of(&hashes[2..])),
                        asks(hashes_from(back, h + 2 - back)),
                        asks(blocks_of(&hashes)),
                    ],
                    ends: true,
                    verdicts: vec![refused(hashes[refused_at], reason)],
                    ..Wanted::default()
                },
            )
        });
    }
}

/// Account blocks. A wrong one does not cost a peer its session. Each is the good one with one thing
/// changed, and the good one shows that a node takes blocks from this peer at all.
fn account_blocks(material: &Material, all: &mut Vec<Attack>) -> Result<()> {
    let with = |change: &dyn Fn(&mut AccountBlock)| {
        let mut b = material.good_block.clone();
        change(&mut b);
        b.hash = b.compute_hash();
        b.signature = material.user.sign(b.hash.bytes()).to_vec();
        b
    };
    // The hash covers neither the key nor the signature. The good block is of another amount.
    let of = |amount: u64| with(&|b| b.amount = WireInt::from_u64(amount));
    let mut other_signature = of(2);
    other_signature.signature = vec![0xBB; 64];
    let mut short_key = of(3);
    short_key.public_key = vec![1; 5];
    let mut other_hash = of(4);
    other_hash.hash = unknown(50);
    let cases = [
        (
            "without plasma",
            with(&|b| {
                b.fused_plasma = 0;
                b.difficulty = 0;
                b.nonce = Nonce::default();
            }),
        ),
        (
            "of a contract",
            with(&|b| b.block_type = BLOCK_TYPE_CONTRACT_SEND),
        ),
        ("of chain 1", with(&|b| b.chain_identifier = 1)),
        ("of type 9", with(&|b| b.block_type = 9)),
        ("of version 9", with(&|b| b.version = 9)),
        (
            "of a momentum that nobody has",
            with(&|b| {
                b.momentum_acknowledged = HashHeight {
                    hash: unknown(51),
                    ..b.momentum_acknowledged
                }
            }),
        ),
        ("with a key of 5 bytes", short_key),
        ("with the signature of nobody", other_signature),
        ("with another hash", other_hash),
    ];
    let mut add = |name: String, b: AccountBlock, taken: bool, target: Option<usize>| {
        let blocks = vec![(b.hash, taken)];
        let raw =
            encode_account_blocks(&[b]).map_err(|e| anyhow!("encode a block {name:?}: {e}"))?;
        all.push(Attack {
            // The good ones change the account, so nothing else runs next to them.
            alone: taken,
            target,
            ..attack(
                format!("Tx: {name}"),
                vec![(TX_MSG, raw)],
                Wanted {
                    blocks,
                    ..Wanted::default()
                },
            )
        });
        Ok::<_, crate::shim::Error>(())
    };
    for (name, b) in cases {
        add(format!("a block {name}"), b, false, None)?;
    }
    // Only one of the two is given each, and both have it afterwards.
    for (target, name) in ["go1", "rs1"].into_iter().enumerate() {
        let good = material.good_block.clone();
        add(format!("a good block to {name}"), good, true, Some(target))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::iter::successors;

    use zenon_nom::decode_detailed_momentum;

    use super::*;
    use NodeImpl::{Go, Rust};

    fn key(n: u8) -> KeyPair {
        KeyPair::from_seed([n; 32])
    }

    /// Forty momentums, of which the last three are real ones.
    fn material() -> Material {
        let variables = PlasmaVariables::defaults();
        let mut hashes: Vec<Hash> = (0..37).map(|n| unknown(10_000 + n)).collect();
        let mut parent = Momentum {
            version: 2,
            hash: hashes[36],
            height: 37,
            timestamp_unix: 1_000,
            next_fusion_price: 1_500,
            next_work_price: 1_500,
            ..Momentum::default()
        };
        let last = [1, 2, 3].map(|n| {
            parent = signed(child(&parent, &variables, 1_000 + 10 * n), &key(1)).momentum;
            hashes.push(parent.hash);
            parent.clone()
        });
        Material {
            chain: Chain { hashes },
            last,
            variables,
            producer_of_head: key(1),
            elected: key(3),
            elected_later: key(5),
            not_elected: key(4),
            user: key(2),
            waiting: AccountBlock {
                version: 1,
                chain_identifier: CHAIN_ID,
                height: 3,
                base_plasma: 21_000,
                fused_plasma: 21_000,
                ..AccountBlock::default()
            },
            good_block: AccountBlock {
                version: 1,
                chain_identifier: CHAIN_ID,
                height: 7,
                public_key: key(2).public.to_vec(),
                ..AccountBlock::default()
            },
        }
    }

    fn named(name: &str) -> Attack {
        let all = attacks(&material()).expect("attacks");
        let found = all.into_iter().find(|a| a.name == name);
        found.unwrap_or_else(|| panic!("no attack {name}"))
    }

    /// The course of a node that does what is wanted.
    fn right(attack: &Attack) -> Course {
        let said = attack.wanted.said.iter().map(|s| match s {
            Said::Message(c, p) => (*c, p.clone()),
            Said::Blocks(_) | Said::AsManyAsFit(_) => panic!("not for this test"),
        });
        let end = if attack.wanted.ends {
            End::Ended
        } else {
            End::Open
        };
        Course {
            before: attack.before.as_ref().map(|b| Box::new(right(b))),
            status: Some(status()),
            said: said.collect(),
            verdicts: attack.wanted.verdicts.clone(),
            ..Course::new(String::new(), end)
        }
    }

    fn status() -> Vec<u8> {
        material().chain.status().rlp_encode()
    }

    #[test]
    fn what_go_zenon_v1_does_is_no_finding() {
        for attack in attacks(&material()).expect("attacks") {
            if !attack.name.starts_with("blocks:") && attack.name != "GetBlocks: an empty list" {
                let course = right(&attack);
                assert_eq!(judge(&attack, &status(), Go, &course), [""; 0]);
                // Of our node as well, but for the one with two faults and a block.
                let ours = judge(&attack, &status(), Rust, &course);
                let both = attack.name == format!("announced: {BOTH_FAULTS}{WITH_BLOCK}");
                assert_eq!(ours.len(), usize::from(both), "{}", attack.name);
            }
        }
    }

    #[test]
    fn a_peer_that_was_never_asked_for_its_momentum_is_a_finding() {
        // What both nodes did when the list of hashes ended with one that they had.
        let attack = named("sync: a side chain whose second one has another changes hash");
        let mut course = right(&attack);
        course.said.truncate(1);
        course.verdicts = vec![NO_NEW_HASHES.into()];
        let wrong = judge(&attack, &status(), Go, &course);
        assert_eq!(wrong.len(), 4, "{wrong:?}");
        assert!(wrong[0].starts_with("it did not send GetBlocks"));
    }

    #[test]
    fn a_momentum_that_is_refused_for_something_else_is_a_finding() {
        let attack = named("NewBlock: data");
        let mut course = right(&attack);
        let hash = attack.wanted.verdicts[0].split(':').next().unwrap();
        course.verdicts = vec![format!("{hash}: momentum timestamp is missing")];
        assert_eq!(judge(&attack, &status(), Go, &course).len(), 1);
        course.verdicts.clear();
        assert_eq!(judge(&attack, &status(), Go, &course).len(), 1);
    }

    #[test]
    fn our_node_may_name_the_other_fault_only_of_a_momentum_with_both_and_a_block() {
        let says = |attack: &Attack, kind, reason: &str| {
            let refused = attack.wanted.verdicts[0].split(':').next().unwrap();
            let course = Course {
                verdicts: vec![format!("{refused}: {reason}")],
                ..right(attack)
            };
            judge(attack, &status(), kind, &course).len()
        };
        let mut declared = 0;
        for attack in attacks(&material()).expect("attacks") {
            let [verdict] = &attack.wanted.verdicts[..] else {
                continue;
            };
            let Some((_, reason)) = verdict.split_once(": ") else {
                continue;
            };
            let name = &attack.name;
            declared += usize::from(attack.wanted.both_faults);
            if attack.wanted.both_faults {
                // Each kind has its own text, and not that of the other.
                assert_eq!(reason, OTHER_CHANGES, "{name}");
                assert_eq!(says(&attack, Go, reason), 0, "{name}");
                assert_eq!(says(&attack, Rust, NOT_ELECTED), 0, "{name}");
                assert_eq!(says(&attack, Go, NOT_ELECTED), 1, "{name}");
                assert_eq!(says(&attack, Rust, reason), 1, "{name}");
                assert_eq!(
                    says(&attack, Rust, "momentum data must be zero"),
                    1,
                    "{name}"
                );
            } else {
                // The same two texts are a finding everywhere else, in both directions.
                for kind in [Go, Rust] {
                    for other in [OTHER_CHANGES, REFUSED_BEFORE, NOT_ELECTED] {
                        let wrong = usize::from(other != reason);
                        assert_eq!(says(&attack, kind, other), wrong, "{name}");
                    }
                }
            }
        }
        assert_eq!(declared, 1);
    }

    #[test]
    fn no_attack_is_answered_from_what_another_one_left_behind() {
        // The faults that the hash of a momentum does not cover, or that end with time. No node may
        // remember it for them.
        let not_remembered = |verdict: &str| {
            let reason = verdict
                .split_once(": ")
                .map_or(verdict, |(_, reason)| reason);
            [NOT_ELECTED, EARLY, IN_THE_FUTURE].contains(&reason)
                || reason.starts_with("momentum signature is")
                || reason.starts_with("momentum publicKey is")
        };
        let mut found: BTreeMap<Hash, Vec<Attack>> = BTreeMap::new();
        for attack in attacks(&material()).expect("attacks") {
            let mut momentums = Vec::new();
            for part in successors(Some(&attack), |a| a.before.as_deref()) {
                for (code, payload) in &part.send {
                    if *code == NEW_BLOCK_MSG {
                        momentums.extend(decode_detailed_momentum(payload));
                    } else if *code == BLOCKS_MSG {
                        momentums.extend(decode_detailed_momentums(payload).unwrap_or_default());
                    }
                }
                match &part.offers {
                    Offers::Chain(_, all) => momentums.extend(all.clone()),
                    Offers::Always(_, Some(raw)) => {
                        momentums.extend(decode_detailed_momentums(raw).expect("momentums"));
                    }
                    _ => {}
                }
            }
            // What is sent twice is so within its attack ([`Attack::before`]).
            let hashes: BTreeSet<_> = momentums.iter().map(|d| d.momentum.hash).collect();
            for hash in hashes {
                found.entry(hash).or_default().push(attack.clone());
            }
        }
        assert!(found.len() > 30, "{}", found.len());
        found.retain(|_, attacks| attacks.len() > 1);
        let mut names = Vec::new();
        for (hash, attacks) in &found {
            for attack in attacks {
                let refused_here = successors(Some(attack), |a| a.before.as_deref())
                    .flat_map(|part| &part.wanted.verdicts)
                    .filter(|v| v.contains(&hash.to_string()[..8]))
                    .all(|v| not_remembered(v));
                assert!(refused_here, "{} shares {hash}", attack.name);
                names.push(attack.name.clone());
            }
        }
        // The good momentum with a wrong seal, on three ways, the first one of three side chains, the
        // one that is early, by two pillars on three ways, and the one of the distant future.
        assert_eq!(found.len(), 4, "{names:?}");
        assert_eq!(names.len(), (13 + 4 + 4) + 3 + 2 * 3 + 3, "{names:?}");
    }

    #[test]
    fn what_was_sent_before_has_to_be_refused_as_well() {
        let mut twice = 0;
        for attack in attacks(&material()).expect("attacks") {
            if attack.before.is_none() {
                continue;
            }
            twice += 1;
            let good = right(&attack);
            let before = good.before.clone().expect("a session before it");
            let with = |before: Option<Course>| Course {
                before: before.map(Box::new),
                ..good.clone()
            };
            let mut wrong = vec![with(None)];
            let other_ends = [End::Open, End::Ended, End::Silent, End::NoSession];
            for end in other_ends.into_iter().filter(|e| *e != before.end) {
                let before = Course {
                    end,
                    ..(*before).clone()
                };
                wrong.push(with(Some(before)));
            }
            wrong.push(with(Some(Course {
                status: None,
                ..(*before).clone()
            })));
            wrong.push(with(Some(Course {
                verdicts: Vec::new(),
                ..*before
            })));
            for course in wrong {
                let wrong = judge(&attack, &status(), Go, &course);
                assert_eq!(wrong.len(), 1, "{}: {wrong:?}", attack.name);
                assert!(wrong[0].contains("before it"), "{wrong:?}");
            }
        }
        assert_eq!(twice, 6);
    }

    #[test]
    fn the_log_is_read_for_both_sessions() {
        let attack = named(&format!("announced: {OTHER_CHANGES_HASH}, refused before"));
        let hash = attack.wanted.verdicts[0]
            .split([' ', ':'])
            .nth(1)
            .expect("a hash")
            .to_owned();
        let mut course = Course {
            peer: "bbbb".into(),
            ..right(&attack)
        };
        course.before.as_mut().expect("one before").peer = "aaaa".into();
        let second = format!("level=warn msg=\"momentum batch rejected\" peer=bbbb hash={hash} err=\"{REFUSED_BEFORE}\"\n");
        assert!(!course.read_log(&attack, &second));
        assert_eq!(judge(&attack, &status(), Go, &course).len(), 1);
        let first = format!("level=debug msg=\"relayed momentum not imported\" peer=aaaa height=41 hash={hash} err=\"protocol: side-chain rejected from peer 0000000000000000 at height 41 ({hash}): {OTHER_CHANGES}\"\n");
        assert!(!course.read_log(&attack, &first));
        assert!(course.read_log(&attack, &(first + &second)));
        assert_eq!(judge(&attack, &status(), Go, &course), [""; 0]);
    }

    #[test]
    fn an_announced_momentum_is_the_only_answer() {
        let mut found = 0;
        for attack in attacks(&material()).expect("attacks") {
            let Some(name) = attack.name.strip_prefix("announced: a") else {
                continue;
            };
            let Some(Race::Question((code, question))) = &attack.wanted.race else {
                continue;
            };
            found += 1;
            assert!(attack.offers.answer(*code, question).is_none(), "{name}");
            let (code, raw) = attack
                .offers
                .answer(GET_BLOCKS_MSG, &encode_hash_list(&[unknown(1)]))
                .expect("an answer");
            assert_eq!(code, BLOCKS_MSG);
            assert_eq!(decode_detailed_momentums(&raw).expect("one").len(), 1);
        }
        // On its own, after it was passed on, and with a block.
        assert_eq!(found, 7 + 3 + 2);
    }

    #[test]
    fn the_end_the_status_and_every_message_count() {
        let attack = named("hashes back: 3 of the head");
        let good = right(&attack);
        for end in [End::Silent, End::Ended, End::NoSession] {
            let course = Course {
                end,
                ..good.clone()
            };
            assert_eq!(judge(&attack, &status(), Go, &course).len(), 1);
        }
        for status_sent in [None, Some(status()[1..].to_vec())] {
            let course = Course {
                status: status_sent,
                ..good.clone()
            };
            assert_eq!(judge(&attack, &status(), Go, &course).len(), 1);
        }
        let mut more = good.clone();
        more.said.push((BLOCK_HASHES_MSG, vec![0xC0]));
        assert_eq!(judge(&attack, &status(), Go, &more).len(), 1);
        assert!(!same_bytes(&attack, &good, &more));
        let mut other = good.clone();
        other.said[0].1[5] ^= 1;
        assert_eq!(judge(&attack, &status(), Go, &other).len(), 1);
    }

    #[test]
    fn only_what_is_named_may_come_or_not() {
        let attack = named("announced: a producer that is none");
        let good = right(&attack);
        let Some(Race::Question(question)) = attack.wanted.race.clone() else {
            panic!("no race");
        };
        let mut asked = good.clone();
        asked.said.push(question.clone());
        assert_eq!(judge(&attack, &status(), Go, &asked), [""; 0]);
        assert!(same_bytes(&attack, &good, &asked));
        // Once, and only this one.
        asked.said.push(question);
        assert_eq!(judge(&attack, &status(), Go, &asked).len(), 1);
        assert!(!same_bytes(&attack, &good, &asked));
        asked.said = vec![hashes_from(40, 1)];
        assert_eq!(judge(&attack, &status(), Go, &asked).len(), 1);

        // The status only if the node ends the session for the first message.
        for (name, wrong) in [
            ("status: version 60", 0),
            ("status: twice", 1),
            ("status: none", 1),
        ] {
            let attack = named(name);
            let course = Course {
                status: None,
                ..right(&attack)
            };
            assert_eq!(
                judge(&attack, &status(), Go, &course).len(),
                wrong,
                "{name}"
            );
        }
    }

    #[test]
    fn both_kinds_of_nodes_log_the_same_verdict() {
        let hash = "82b94d207804026ef2c3b9a0de2afd7bd53501f5991df06f026d409c507f7953";
        let go = |err: &str| {
            format!("2026-12-28T14:46:53Z level=warn msg=\"momentum batch rejected\" peer=c9181ba25805b0fe addr=/ip4/127.0.0.1/tcp/60230 height=224 hash={hash} err=\"{err}\"\n")
        };
        let rust = |reason: &str| {
            format!("2026-12-28T14:46:53Z level=info msg=\"momentum import failed\" peer=c9181ba25805b0fe0a96 momentum=224 hash=82b94d20 reason=\"{reason}\"\n\
                     2026-12-28T14:46:53Z level=warn msg=\"quarantining peer after rejected side-chain\" peer_id=c9181ba25805b0fe0a96 reason=\"{reason}\" period=1h0m0s\n")
        };
        let side = |why: &str| {
            format!(
                "side-chain momentum HashHeight {{ hash: {hash}, height: 224 }} rejected: {why}"
            )
        };
        let peer = "c9181ba25805b0fe";
        let want = [format!("refused {hash}: momentum data must be zero")];
        assert_eq!(verdicts(&go("momentum data must be zero"), peer), want);
        assert_eq!(
            verdicts(&rust(&side("momentum data must be zero")), peer),
            want
        );
        let before = [format!("refused {hash}: {REFUSED_BEFORE}")];
        assert_eq!(verdicts(&go(REFUSED_BEFORE), peer), before);
        assert_eq!(
            verdicts(
                &rust(&side("side-chain momentum was already rejected")),
                peer
            ),
            before
        );
        let body = format!(
            "uncommitted body error at HashHeight {{ hash: {hash}, height: 224 }}: {OTHER_CHANGES}"
        );
        let want = [format!("refused {hash}: {OTHER_CHANGES}")];
        assert_eq!(verdicts(&rust(&body), peer), want);
        assert_eq!(verdicts(&go(OTHER_CHANGES), peer), want);
        // Our node has a second line about a momentum that is not what its hash says.
        let forged =
            "level=warn msg=\"sync peer delivered a forged momentum\" peer=c9181ba25805b0fe\n";
        let body = |why: &str| {
            let at = format!("{{ hash: {hash}, height: 224 }}");
            forged.to_owned() + &rust(&format!("uncommitted body error at HashHeight {at}: {why}"))
        };
        assert_eq!(verdicts(forged, peer), [FORGED]);
        assert_eq!(verdicts(&body(OTHER_HASH), peer), [FORGED]);
        assert_eq!(verdicts(&body(OTHER_CHANGES), peer).len(), 2);
        // Another peer, and something that is no verdict.
        assert_eq!(verdicts(&go("x"), "c9181ba25805b0ff"), [""; 0]);
        assert_eq!(
            verdicts(
                "level=info msg=\"peer connected\" peer=c9181ba25805b0fe",
                peer
            ),
            [""; 0]
        );
        // What was only passed on.
        let digits = &hash[..8];
        let relayed_go = |err: &str| {
            format!("2026-12-28T14:46:53Z level=debug msg=\"relayed momentum not imported\" peer=c9181ba25805b0fe height=224 hash={hash} err=\"{err}\"\n")
        };
        let relayed_rust = |reason: &str| {
            format!("2026-12-28T14:46:53Z level=debug msg=\"relayed momentum not imported\" peer=c9181ba25805b0fe0a96 momentum=224 hash={digits} reason=\"{reason}\"\n")
        };
        let of_go = |why: &str| {
            format!("protocol: side-chain rejected from peer 0000000000000000 at height 224 ({hash}): {why}")
        };
        for (go, ours, reason) in [
            (of_go(NOT_ELECTED), side(NOT_ELECTED), NOT_ELECTED),
            (
                of_go(REFUSED_BEFORE),
                side("side-chain momentum was already rejected"),
                REFUSED_BEFORE,
            ),
            (
                format!("protocol: {EARLY}: {IN_THE_FUTURE}"),
                EARLY.to_owned(),
                EARLY,
            ),
            (
                format!("protocol: {MISPLACED}"),
                format!("{MISPLACED_OF_OURS}. First momentum Prev is {{{hash} 224}} but he have {{{hash} 224}}"),
                MISPLACED,
            ),
            ("disk full".into(), "disk full".into(), "disk full"),
        ] {
            let want = [format!("not imported {digits}: {reason}")];
            assert_eq!(verdicts(&relayed_go(&go), peer), want);
            assert_eq!(verdicts(&relayed_rust(&ours), peer), want);
        }
        let ended_go = |err: &str| {
            format!("2026-12-28T14:46:53Z level=warn msg=\"sync session ended with error\" peer=c9181ba25805b0fe targetHeight=224 err=\"{err}\"\n")
        };
        let ended_rust = |reason: &str| {
            format!("2026-12-28T14:46:53Z level=warn msg=\"sync session ended early\" peer_id=c9181ba25805b0fe0a96 peer_height=224 reason=\"{reason}\"\n")
        };
        let early = ended_go(&format!("protocol: {EARLY}: {IN_THE_FUTURE}"));
        for ended in [early, ended_rust(EARLY)] {
            assert_eq!(verdicts(&ended, peer), [ENDED_FOR_EARLY]);
        }
        for ended in [ended_go(IN_THE_FUTURE), ended_rust("sync origin rejected")] {
            assert_eq!(verdicts(&ended, peer), [""; 0]);
        }
        assert_eq!(
            verdicts(&rust("request budget \\\"x\\\" exceeded"), peer),
            ["quarantined: request budget \"x\" exceeded"]
        );
    }

    #[test]
    fn an_answer_that_ends_too_early_or_too_late_is_found() {
        let of = |n: u64| {
            signed(
                child(&material().last[2], &material().variables, n),
                &key(1),
            )
        };
        let momentums: Vec<_> = (0..200).map(of).collect();
        let hashes: Vec<Hash> = momentums.iter().map(|d| d.momentum.hash).collect();
        let raw = |n: usize| encode_detailed_momentums(&momentums[..n]).expect("encoded");
        assert!(as_many_as_fit(&hashes, &raw(128)).is_ok());
        assert!(as_many_as_fit(&hashes, &raw(127)).is_err());
        assert!(as_many_as_fit(&hashes, &raw(129)).is_err());
        assert!(as_many_as_fit(&hashes, &raw(200)).is_err());
        assert!(as_many_as_fit(&hashes, &raw(0)).is_err());
        assert!(as_many_as_fit(&hashes[..60], &raw(60)).is_ok());
        assert!(as_many_as_fit(&hashes[..60], &raw(1)).is_err());
        assert!(as_many_as_fit(&hashes[..60], &raw(61)).is_err());
        assert!(as_many_as_fit(&hashes[1..60], &raw(59)).is_err());

        // Momentums of 900 KB: the third one is above the limit, and the last.
        let large: Vec<_> = (0..5)
            .map(|n| {
                let mut d = of(n);
                d.momentum.data = vec![1; 900_000];
                d
            })
            .collect();
        let hashes: Vec<Hash> = large.iter().map(|d| d.momentum.hash).collect();
        for (n, fits) in [(2, false), (3, true), (4, false), (5, false)] {
            let raw = encode_detailed_momentums(&large[..n]).expect("encoded");
            assert_eq!(as_many_as_fit(&hashes, &raw).is_ok(), fits, "{n}");
        }
    }

    #[test]
    fn a_peer_answers_as_one_with_its_chain() {
        let attack = named("sync: a side chain that begins with a wrong producer");
        let mut course = Vec::new();
        for said in &attack.wanted.said {
            let Said::Message(code, payload) = said else {
                panic!("a question");
            };
            course.push(attack.offers.answer(*code, payload).expect("an answer"));
        }
        let hashes = |m: &Message| decode_hash_list(&m.1, 512).expect("hashes");
        let blocks = |m: &Message| -> Vec<Hash> {
            let all = decode_detailed_momentums(&m.1).expect("momentums");
            all.iter().map(|d| d.momentum.hash).collect()
        };
        let chain = material().chain;
        let side = blocks(&course[3]);
        assert_eq!(side.len(), 3);
        assert_eq!(hashes(&course[0]), side[2..]);
        assert_eq!(blocks(&course[1]), side[2..]);
        // Heights 41 down to 11.
        let back = hashes(&course[2]);
        assert_eq!(back.len(), 31);
        assert_eq!(back[..4], [side[2], side[1], side[0], chain.at(38)]);
        assert_eq!(back[30], chain.at(11));
        assert!(!chain.hashes.contains(&side[0]));
    }

    #[test]
    fn hashes_are_counted_as_go_zenon_v1_does() {
        let chain = Chain {
            hashes: (0..600).map(unknown).collect(),
        };
        let heights = |found: Vec<Hash>| {
            let at = |h: &Hash| chain.hashes.iter().position(|x| x == h).unwrap() as u64 + 1;
            (found.len(), found.first().map(at), found.last().map(at))
        };
        let from = |n, amount| heights(chain.hashes_from(n, amount));
        assert_eq!(from(0, 1), (512, Some(600), Some(89)));
        assert_eq!(from(0, 5), (4, Some(4), Some(1)));
        assert_eq!(from(7, 16), (16, Some(22), Some(7)));
        assert_eq!(from(7, 0), (0, None, None));
        assert_eq!(from(600, 10), (1, Some(600), Some(600)));
        assert_eq!(from(601, 10), (0, None, None));
        assert_eq!(from(50, u64::MAX), (512, Some(561), Some(50)));
        assert_eq!(from(u64::MAX, u64::MAX), (0, None, None));
        let back = |n, amount| heights(chain.backward(n, amount));
        assert_eq!(back(600, 3), (3, Some(598), Some(600)));
        assert_eq!(back(600, 0), (0, None, None));
        assert_eq!(back(600, 513), (512, Some(89), Some(600)));
        assert_eq!(back(1, 5), (1, Some(1), Some(1)));
    }
}
