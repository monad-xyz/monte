//! Tests of the seed decoders and the map walk against one market's real
//! order book objects, captured from mainnet. The captured bytes and the
//! values expected of them are at the end of the file.

use monte_core::Side;

use super::*;
use crate::sui_bcs::DecodeError;

/// Order ID, account, size, reduce-only, expiration, client order ID.
type ExpectedOrder = (u128, u64, u64, bool, Option<u64>, Option<u64>);

fn bytes(hex_text: &str) -> Vec<u8> {
    hex::decode(hex_text).expect("test vectors are hex")
}

fn id(text: &str) -> ObjectId {
    MarketId::from_hex(text).expect("a 0x object ID").0
}

fn expected(orders: &[ExpectedOrder]) -> Vec<SeedOrder> {
    orders
        .iter()
        .map(|order| SeedOrder {
            order_id: order.0,
            account_id: order.1,
            size: order.2,
            reduce_only: order.3,
            expiration_timestamp_ms: order.4,
            integrator_info: None,
            client_order_id: order.5,
        })
        .collect()
}

fn orderbook() -> OrderbookHeader {
    decode_clearing_house(&bytes(CLEARING_HOUSE))
        .expect("the clearing house decodes")
        .1
}

fn asks_map() -> MapHeader {
    decode_map(&bytes(ASKS_MAP)).expect("the asks map decodes")
}

fn bids_map() -> MapHeader {
    decode_map(&bytes(BIDS_MAP)).expect("the bids map decodes")
}

fn supply_all(walk: &mut MapWalk, nodes: &[(u64, u64, &str, &str)]) {
    for (node_id, _, value_type, value) in nodes {
        walk.supply(*node_id, value_type, &bytes(value))
            .expect("a captured node decodes");
    }
}

fn asks_walk() -> MapWalk {
    let mut walk = MapWalk::new(Side::Sell, asks_map());
    supply_all(&mut walk, &ASKS_NODES);
    walk
}

fn bids_walk() -> MapWalk {
    let mut walk = MapWalk::new(Side::Buy, bids_map());
    supply_all(&mut walk, &BIDS_NODES);
    walk
}

fn seed() -> BookSeed {
    BookSeed::assemble(
        MarketId(id(MARKET)),
        CHECKPOINT,
        CLEARING_HOUSE_VERSION,
        &orderbook(),
        asks_walk().finish().expect("the asks walk"),
        bids_walk().finish().expect("the bids walk"),
    )
    .expect("the seed assembles")
}

#[track_caller]
fn assert_inconsistent<T: std::fmt::Debug>(result: Result<T, SeedError>, mentions: &str) {
    match result {
        Err(SeedError::Inconsistent(reason)) => {
            assert!(reason.contains(mentions), "{reason:?} lacks {mentions:?}")
        }
        other => panic!("expected an inconsistent read, got {other:?}"),
    }
}

/// The node's captured bytes.
fn node(nodes: &[(u64, u64, &str, &str)], node_id: u64) -> Vec<u8> {
    let (_, _, _, value) = nodes
        .iter()
        .find(|(id, ..)| *id == node_id)
        .expect("a captured node");
    bytes(value)
}

#[test]
fn decodes_a_clearing_house_to_its_order_book() {
    assert!(CLEARING_HOUSE_TYPE.starts_with(CLEARING_HOUSE_TYPE_PREFIX));
    let contents = bytes(CLEARING_HOUSE);
    let (object_id, orderbook) = decode_clearing_house(&contents).unwrap();
    assert_eq!(object_id, id(MARKET));
    assert_eq!(
        orderbook,
        OrderbookHeader {
            id: id(ORDERBOOK_ID),
            counter: ORDERBOOK_COUNTER,
            best_ask_price: BEST_ASK_PRICE,
            best_bid_price: BEST_BID_PRICE,
        }
    );

    let mut longer = contents.clone();
    longer.push(0);
    assert_eq!(
        decode_clearing_house(&longer),
        Err(DecodeError::TrailingBytes { remaining: 1 })
    );
    assert!(matches!(
        decode_clearing_house(&contents[..contents.len() - 1]),
        Err(DecodeError::Truncated { .. })
    ));
}

#[test]
fn decodes_the_map_headers() {
    assert_eq!(ASKS_MAP_TYPE, MAP_TYPE);
    assert_eq!(BIDS_MAP_TYPE, MAP_TYPE);
    assert_eq!(
        asks_map(),
        MapHeader {
            id: id(ASKS_MAP_ID),
            size: ASKS_SIZE,
            root: ASKS_ROOT,
            first: ASKS_FIRST,
        }
    );
    assert_eq!(
        bids_map(),
        MapHeader {
            id: id(BIDS_MAP_ID),
            size: BIDS_SIZE,
            root: BIDS_ROOT,
            first: BIDS_FIRST,
        }
    );
    let mut longer = bytes(ASKS_MAP);
    longer.push(0);
    assert_eq!(
        decode_map(&longer),
        Err(DecodeError::TrailingBytes { remaining: 1 })
    );
}

#[test]
fn decodes_a_branch_and_its_leaves() {
    let (root, _, root_type, root_bytes) = ASKS_NODES[0];
    assert_eq!(root, ASKS_ROOT);
    assert_eq!(root_type, BRANCH_TYPE);
    assert_eq!(
        decode_branch(&bytes(root_bytes)),
        Ok(Node::Branch {
            keys: ASKS_BRANCH_KEYS.to_vec(),
            kids: ASKS_BRANCH_KIDS.to_vec(),
        })
    );

    for (nodes, leaves, orders_expected) in [
        (&ASKS_NODES[..], &ASKS_LEAVES[..], &ASKS_ORDERS[..]),
        (&BIDS_NODES[..], &BIDS_LEAVES[..], &BIDS_ORDERS[..]),
    ] {
        let mut decoded = Vec::new();
        for (leaf_id, len, next) in leaves {
            let (_, _, leaf_type, _) = nodes
                .iter()
                .find(|(id, ..)| id == leaf_id)
                .expect("a captured leaf");
            assert_eq!(*leaf_type, LEAF_TYPE);
            let Ok(Node::Leaf { orders, next: link }) = decode_leaf(&node(nodes, *leaf_id)) else {
                panic!("leaf {leaf_id} does not decode");
            };
            assert_eq!(orders.len(), *len);
            assert_eq!(link, *next);
            decoded.extend(orders);
        }
        assert_eq!(decoded, expected(orders_expected));
    }

    let mut longer = node(&ASKS_NODES, ASKS_FIRST);
    longer.push(0);
    assert_eq!(
        decode_leaf(&longer),
        Err(DecodeError::TrailingBytes { remaining: 1 })
    );
}

/// No order resting at the captured checkpoint was placed through an
/// integrator, so these bytes are built here from the published layout
/// rather than captured.
#[test]
fn decodes_an_order_placed_through_an_integrator() {
    let order_id = ASKS_ORDERS[0].0;
    let mut leaf = vec![1];
    leaf.extend(order_id.to_le_bytes());
    leaf.extend(77u64.to_le_bytes());
    leaf.extend(5_000u64.to_le_bytes());
    leaf.push(1);
    leaf.push(0);
    leaf.push(1);
    leaf.extend(9u32.to_le_bytes());
    leaf.extend(250u32.to_le_bytes());
    leaf.push(1);
    leaf.extend(42u64.to_le_bytes());
    leaf.extend(0u64.to_le_bytes());
    assert_eq!(
        decode_leaf(&leaf),
        Ok(Node::Leaf {
            orders: vec![SeedOrder {
                order_id,
                account_id: 77,
                size: 5_000,
                reduce_only: true,
                expiration_timestamp_ms: None,
                integrator_info: Some(IntegratorInfo {
                    integrator_id: 9,
                    integrator_fee: 250,
                }),
                client_order_id: Some(42),
            }],
            next: 0,
        })
    );
}

#[test]
fn walks_each_map_from_its_root_to_the_chains_orders() {
    let mut asks = MapWalk::new(Side::Sell, asks_map());
    assert_eq!(asks.wanted(), [ASKS_ROOT]);
    asks.supply(ASKS_ROOT, BRANCH_TYPE, &node(&ASKS_NODES, ASKS_ROOT))
        .unwrap();
    assert_eq!(asks.wanted(), ASKS_BRANCH_KIDS);
    supply_all(&mut asks, &ASKS_NODES);
    assert!(asks.wanted().is_empty());
    assert_eq!(asks.finish().unwrap(), expected(&ASKS_ORDERS));

    // The bids fit in one leaf, which is the root.
    let mut bids = MapWalk::new(Side::Buy, bids_map());
    assert_eq!(BIDS_ROOT, BIDS_FIRST);
    assert_eq!(bids.wanted(), [BIDS_ROOT]);
    supply_all(&mut bids, &BIDS_NODES);
    assert!(bids.wanted().is_empty());
    assert_eq!(bids.finish().unwrap(), expected(&BIDS_ORDERS));
}

#[test]
fn a_seed_builds_the_chains_book() {
    let seed = seed();
    assert_eq!(seed.market, MarketId(id(MARKET)));
    assert_eq!(seed.checkpoint, CHECKPOINT);
    assert_eq!(seed.version, CLEARING_HOUSE_VERSION);
    assert_eq!(seed.counter, ORDERBOOK_COUNTER);

    let resting: Vec<(u128, u64, u64)> = ASKS_ORDERS
        .iter()
        .chain(&BIDS_ORDERS)
        .map(|order| (order.0, order.1, order.2))
        .collect();
    assert_eq!(seed.orders().len(), ASKS_ORDERS.len() + BIDS_ORDERS.len());
    assert_eq!(seed.resting().collect::<Vec<_>>(), resting);

    let book = seed.book();
    assert_eq!(book.order_count(), resting.len());
    // The book's priority order is the seed's order.
    let held: Vec<(u128, u64, u64)> = book
        .orders()
        .iter()
        .map(|order| (order.order_id, order.account_id, order.size_raw))
        .collect();
    assert_eq!(held, resting);
    assert_eq!(book.best(Side::Sell), Some(BEST_ASK_LEVEL));
    assert_eq!(book.best(Side::Buy), Some(BEST_BID_LEVEL));
    assert_eq!(Some(BEST_ASK_LEVEL.0), BEST_ASK_PRICE);
    assert_eq!(Some(BEST_BID_LEVEL.0), BEST_BID_PRICE);
    assert_eq!(book.levels(Side::Sell).count(), ASK_LEVELS);
    assert_eq!(book.levels(Side::Buy).count(), BID_LEVELS);
}

#[test]
fn reading_the_same_nodes_twice_yields_the_same_book() {
    let once = seed();

    let mut asks = asks_walk();
    supply_all(&mut asks, &ASKS_NODES);
    let mut bids = bids_walk();
    supply_all(&mut bids, &BIDS_NODES);
    let twice = BookSeed::assemble(
        MarketId(id(MARKET)),
        CHECKPOINT,
        CLEARING_HOUSE_VERSION,
        &orderbook(),
        asks.finish().unwrap(),
        bids.finish().unwrap(),
    )
    .unwrap();

    assert_eq!(twice, once);
    let (once, twice) = (once.book(), twice.book());
    assert_eq!(twice.orders(), once.orders());
    for side in [Side::Sell, Side::Buy] {
        assert_eq!(
            twice.levels(side).collect::<Vec<_>>(),
            once.levels(side).collect::<Vec<_>>()
        );
    }
}

#[test]
fn nothing_read_is_newer_than_the_clearing_house() {
    for version in [ASKS_MAP_VERSION, BIDS_MAP_VERSION] {
        check_version("an order map", version, CLEARING_HOUSE_VERSION).unwrap();
    }
    for (_, version, ..) in ASKS_NODES.iter().chain(&BIDS_NODES) {
        check_version("a map node", *version, CLEARING_HOUSE_VERSION).unwrap();
    }
    // The newest node was written by the transaction that last wrote the
    // clearing house, so the bound is tight.
    let newest = ASKS_NODES
        .iter()
        .chain(&BIDS_NODES)
        .map(|node| node.1)
        .max();
    assert_eq!(newest, Some(CLEARING_HOUSE_VERSION));
    assert_inconsistent(
        check_version(
            "a map node",
            CLEARING_HOUSE_VERSION + 1,
            CLEARING_HOUSE_VERSION,
        ),
        "above the clearing house's",
    );
}

#[test]
fn a_tree_whose_nodes_do_not_fit_together_is_refused() {
    // A leaf read in another leaf's place.
    let mut swapped = asks_walk();
    swapped
        .supply(
            ASKS_BRANCH_KIDS[1],
            LEAF_TYPE,
            &node(&ASKS_NODES, ASKS_BRANCH_KIDS[2]),
        )
        .unwrap();
    assert_inconsistent(swapped.finish(), "outside its branch's bounds");

    // A header from a state with one more order.
    let mut header = asks_map();
    header.size += 1;
    let mut walk = MapWalk::new(Side::Sell, header);
    supply_all(&mut walk, &ASKS_NODES);
    assert_inconsistent(
        walk.finish(),
        &format!("its leaves hold {}", ASKS_ORDERS.len()),
    );

    // A header whose first leaf is not where the walk starts.
    let mut header = asks_map();
    header.first = ASKS_BRANCH_KIDS[1];
    let mut walk = MapWalk::new(Side::Sell, header);
    supply_all(&mut walk, &ASKS_NODES);
    assert_inconsistent(walk.finish(), "first leaf");

    // A last leaf that links onward.
    let last = ASKS_BRANCH_KIDS[ASKS_BRANCH_KIDS.len() - 1];
    let mut relinked = node(&ASKS_NODES, last);
    let link_at = relinked.len() - 8;
    relinked[link_at..].copy_from_slice(&7u64.to_le_bytes());
    let mut walk = asks_walk();
    walk.supply(last, LEAF_TYPE, &relinked).unwrap();
    assert_inconsistent(walk.finish(), "links to 7");

    // Asks under the bids' header.
    let mut header = asks_map();
    header.id = bids_map().id;
    let mut walk = MapWalk::new(Side::Buy, header);
    supply_all(&mut walk, &ASKS_NODES);
    assert_inconsistent(walk.finish(), "other side");

    // A branch that names itself: one kid, no keys.
    let mut cycle = vec![0, 1];
    cycle.extend(ASKS_ROOT.to_le_bytes());
    let mut walk = MapWalk::new(Side::Sell, asks_map());
    walk.supply(ASKS_ROOT, BRANCH_TYPE, &cycle).unwrap();
    assert!(walk.wanted().is_empty());
    assert_inconsistent(walk.finish(), "reachable twice");

    // A branch with as many keys as kids.
    let mut uneven = vec![1];
    uneven.extend(ASKS_BRANCH_KEYS[0].to_le_bytes());
    uneven.push(1);
    uneven.extend(ASKS_FIRST.to_le_bytes());
    let mut walk = asks_walk();
    walk.supply(ASKS_ROOT, BRANCH_TYPE, &uneven).unwrap();
    assert_inconsistent(walk.finish(), "1 keys for 1 kids");
}

#[test]
fn a_missing_or_foreign_node_is_refused() {
    let mut walk = MapWalk::new(Side::Sell, asks_map());
    walk.supply(ASKS_ROOT, BRANCH_TYPE, &node(&ASKS_NODES, ASKS_ROOT))
        .unwrap();
    assert!(matches!(walk.finish(), Err(SeedError::Missing(_))));
    assert!(matches!(
        walk.absent(ASKS_BRANCH_KIDS[0]),
        Err(SeedError::Missing(_))
    ));
    // A map that states orders cannot lack its root either.
    assert!(matches!(
        MapWalk::new(Side::Sell, asks_map()).absent(ASKS_ROOT),
        Err(SeedError::Missing(_))
    ));
    assert!(matches!(
        walk.supply(ASKS_BRANCH_KIDS[0], MAP_TYPE, &[]),
        Err(SeedError::UnexpectedType { .. })
    ));
    // A leaf's bytes under the branch type leave bytes over or run short.
    assert!(matches!(
        walk.supply(ASKS_ROOT, BRANCH_TYPE, &node(&ASKS_NODES, ASKS_FIRST)),
        Err(SeedError::Decode { .. })
    ));
}

/// No market had an empty side when the vectors were captured, so both
/// shapes an empty map could take are accepted: no root node, or a root leaf
/// without orders.
#[test]
fn an_empty_map_yields_no_orders() {
    let header = MapHeader {
        id: id(ASKS_MAP_ID),
        size: 0,
        root: 5,
        first: 5,
    };
    let mut walk = MapWalk::new(Side::Sell, header.clone());
    assert_eq!(walk.wanted(), [5]);
    walk.absent(5).unwrap();
    assert!(walk.wanted().is_empty());
    assert!(walk.finish().unwrap().is_empty());

    let mut empty_leaf = vec![0];
    empty_leaf.extend(0u64.to_le_bytes());
    let mut walk = MapWalk::new(Side::Sell, header);
    walk.supply(5, LEAF_TYPE, &empty_leaf).unwrap();
    assert!(walk.wanted().is_empty());
    assert!(walk.finish().unwrap().is_empty());

    let mut orderbook = orderbook();
    orderbook.best_ask_price = None;
    let seed = BookSeed::assemble(
        MarketId(id(MARKET)),
        CHECKPOINT,
        CLEARING_HOUSE_VERSION,
        &orderbook,
        Vec::new(),
        expected(&BIDS_ORDERS),
    )
    .unwrap();
    assert_eq!(seed.orders(), expected(&BIDS_ORDERS));
    assert_eq!(seed.book().best(Side::Sell), None);
}

#[test]
fn a_seed_that_disagrees_with_the_order_book_is_refused() {
    let assemble = |orderbook: &OrderbookHeader, asks: &[ExpectedOrder], bids: &[ExpectedOrder]| {
        BookSeed::assemble(
            MarketId(id(MARKET)),
            CHECKPOINT,
            CLEARING_HOUSE_VERSION,
            orderbook,
            expected(asks),
            expected(bids),
        )
    };
    let stated = orderbook();
    assemble(&stated, &ASKS_ORDERS, &BIDS_ORDERS).unwrap();

    // The best ask was read after it left the header, or before it arrived.
    assert_inconsistent(
        assemble(&stated, &ASKS_ORDERS[1..], &BIDS_ORDERS),
        "the best of the asks",
    );
    assert_inconsistent(assemble(&stated, &ASKS_ORDERS, &[]), "the best of the bids");

    // A header from before the newest order was posted has not issued its
    // counter.
    let newest = ASKS_ORDERS
        .iter()
        .chain(&BIDS_ORDERS)
        .map(|order| order_counter(order.0))
        .max()
        .expect("orders");
    let mut older = stated.clone();
    older.counter = newest - 1;
    assert_inconsistent(
        assemble(&older, &ASKS_ORDERS, &BIDS_ORDERS),
        "has not issued",
    );

    assert_inconsistent(assemble(&stated, &BIDS_ORDERS, &ASKS_ORDERS), "other side");

    let doubled: Vec<ExpectedOrder> = ASKS_ORDERS.iter().chain(&ASKS_ORDERS).copied().collect();
    assert_inconsistent(
        assemble(&stated, &doubled, &BIDS_ORDERS),
        "does not sort after",
    );
}

fn encode_branch(keys: &[u128], kids: &[u64]) -> Vec<u8> {
    let mut bytes = vec![keys.len() as u8];
    bytes.extend(keys.iter().flat_map(|key| key.to_le_bytes()));
    bytes.push(kids.len() as u8);
    bytes.extend(kids.iter().flat_map(|kid| kid.to_le_bytes()));
    bytes
}

/// A leaf of plain orders: no flags, expiration, integrator, or client ID.
fn encode_leaf(orders: &[(u128, u64, u64)], next: u64) -> Vec<u8> {
    let mut bytes = vec![orders.len() as u8];
    for (order_id, account_id, size) in orders {
        bytes.extend(order_id.to_le_bytes());
        bytes.extend(account_id.to_le_bytes());
        bytes.extend(size.to_le_bytes());
        bytes.extend([0, 0, 0, 0]);
    }
    bytes.extend(next.to_le_bytes());
    bytes
}

/// No captured side needed more than one level of branches, so this tree is
/// built here: a root over two branches over four one-order leaves.
#[test]
fn walks_a_tree_with_two_levels_of_branches() {
    let leaves: [(u64, u128); 4] = [(11, 10), (12, 20), (13, 30), (14, 40)];
    let header = MapHeader {
        id: id(ASKS_MAP_ID),
        size: leaves.len() as u64,
        root: 1,
        first: leaves[0].0,
    };
    let build = |third_leaf_order: u128| {
        let mut walk = MapWalk::new(Side::Sell, header.clone());
        assert_eq!(walk.wanted(), [1]);
        walk.supply(1, BRANCH_TYPE, &encode_branch(&[leaves[1].1], &[2, 3]))
            .unwrap();
        assert_eq!(walk.wanted(), [2, 3]);
        walk.supply(
            2,
            BRANCH_TYPE,
            &encode_branch(&[leaves[0].1], &[leaves[0].0, leaves[1].0]),
        )
        .unwrap();
        walk.supply(
            3,
            BRANCH_TYPE,
            &encode_branch(&[leaves[2].1], &[leaves[2].0, leaves[3].0]),
        )
        .unwrap();
        assert_eq!(walk.wanted(), leaves.map(|(leaf_id, _)| leaf_id));
        for (index, (leaf_id, order_id)) in leaves.iter().enumerate() {
            let order_id = if index == 2 {
                third_leaf_order
            } else {
                *order_id
            };
            let next = leaves.get(index + 1).map_or(0, |(next, _)| *next);
            walk.supply(
                *leaf_id,
                LEAF_TYPE,
                &encode_leaf(&[(order_id, 7, 100)], next),
            )
            .unwrap();
        }
        assert!(walk.wanted().is_empty());
        walk.finish()
    };

    let order_ids: Vec<u128> = build(leaves[2].1)
        .unwrap()
        .iter()
        .map(|order| order.order_id)
        .collect();
    assert_eq!(order_ids, leaves.map(|(_, order_id)| order_id));

    // An order under the second branch that belongs under the first: the
    // root's key bounds it two levels down.
    assert_inconsistent(build(leaves[1].1), "outside its branch's bounds");
}

#[test]
fn huge_untrusted_map_size_does_not_oom_on_finish() {
    let header = MapHeader {
        id: id(ASKS_MAP_ID),
        size: u64::MAX,
        root: 1,
        first: 1,
    };
    let mut walk = MapWalk::new(Side::Sell, header);
    walk.supply(1, LEAF_TYPE, &encode_leaf(&[(10, 7, 100)], 0))
        .unwrap();
    assert_inconsistent(walk.finish(), "its leaves hold 1");
}

// Generated by a script from mainnet GraphQL answers for one market as of
// checkpoint 353600000: the bytes are each object's BCS, the expected values
// the service's own JSON rendering of the same object.
const MARKET: &str = "0x05b5c3bea84c4b8f33cf592d899008336dcbae8c9c6c75b2f8e7b8f7878744c1";
const CHECKPOINT: u64 = 353_600_000;
const CLEARING_HOUSE_VERSION: u64 = 1_134_388_741;
const CLEARING_HOUSE_TYPE: &str = "0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::clearing_house::ClearingHouse<0xdba34672e30cb065b1f93e3ab55318768fd6fef66c15942c9f7cb846e2f900e7::usdc::USDC>";
/// The clearing house object's contents.
const CLEARING_HOUSE: &str = concat!(
    "05b5c3bea84c4b8f33cf592d899008336dcbae8c9c6c75b2f8e7b8f7878744c10200000000000000",
    "00000000000100000004000100983a0000000000003075000000000000010000000000000040420f",
    "00000000000010a5d4e8000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000004bfc91b8e00000000",
    "000000000000000000000000000000000000000000008062175ed158000000000000000000000000",
    "0000000000000000000000000000e0c27786d2ffffffffffffffffffffffffffffffffffffffffff",
    "ffffffffff002026ca4599010000000000000000000000000000000000000000000000000000008d",
    "49fd1a070000000000000000000000000000000000000000000000000000406352bfc60100000000",
    "000000000000000000000000000000000000000000010080c6a47e8d030000000000000000000000",
    "000000000000000000000000000080ee3600000000000074b7010000000060ea00000000000080ee",
    "360000000000881300000000000060ea000000000000000064a7b3b6e00d00000000000000000000",
    "000000000000000000000000000050000000000000000000e8890423c78a00000000000000000000",
    "00000000000000000000000000000000909dceda8237000000000000000000000000000000000000",
    "0000000000000000b2d3595bf00600000000000000000000000000000000000000000000000000c0",
    "d0d335a51a00000000000000000000000000000000000000000000000000000014bbf08ac6020000",
    "00000000000000000000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000064a7b3b6e00d000000000000000000000000000000000000",
    "000000000000454ddeefa47b82a3940000000000000000000000000000000000000000000000454d",
    "deefa47b82a3940000000000000000000000000000000000000000000000a9dc0554a20100007700",
    "a9d220d3cd7dffffffffffffffffffffffffffffffffffffffffffffffff08de0954a2010000f1f4",
    "2fe0177aed8effffffffffffffffffffffffffffffffffffffffffffffff08de0954a201000000be",
    "641107c093160000000000000000000000000000000000000000000000001e3f00e275c8df514e02",
    "00000000000000000000000000000000000000000000efc75c09c6ece95b6f90a939568268913c81",
    "0f5e759d878064f0ca38c446c8d16f88fb030000000001c0daa847262b0000014016d31e232b0000",
);
const ORDERBOOK_ID: &str = "0xefc75c09c6ece95b6f90a939568268913c810f5e759d878064f0ca38c446c8d1";
const ORDERBOOK_COUNTER: u64 = 66_816_111;
const BEST_ASK_PRICE: Option<u64> = Some(47_443_411_000_000);
const BEST_BID_PRICE: Option<u64> = Some(47_429_841_000_000);

const ASKS_MAP_TYPE: &str = "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Map<0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::orderbook::Order>";
/// The asks map object's contents.
const ASKS_MAP: &str = concat!(
    "484bfc998009bc0b023434f44a8f2ac43e79c28367512702579c2a8542f2b2f62000000000000000",
    "8a60000000000000b3090000000000001e6000000000008005000000000000000d00000000000000",
    "140000000000000005000000000000000d000000000000001400000000000000",
);
const ASKS_MAP_ID: &str = "0x484bfc998009bc0b023434f44a8f2ac43e79c28367512702579c2a8542f2b2f6";
const ASKS_MAP_VERSION: u64 = 1_134_388_688;
const ASKS_SIZE: u64 = 32;
const ASKS_ROOT: u64 = 2_483;
const ASKS_FIRST: u64 = 9_223_372_036_854_800_414;
const ASKS_BRANCH_KEYS: [u128; 3] = [
    1_583_550_377_937_427_033_707_511_821_590_383,
    1_587_764_259_919_904_875_130_912_781_587_133,
    1_592_707_765_970_730_150_449_381_389_584_039,
];
const ASKS_BRANCH_KIDS: [u64; 4] = [
    9_223_372_036_854_800_414,
    9_223_372_036_854_778_293,
    9_223_372_036_854_778_292,
    9_223_372_036_854_778_290,
];
/// Each leaf of the asks map in key order: its node ID, how many orders it
/// holds, and the node ID it links to.
const ASKS_LEAVES: [(u64, usize, u64); 4] = [
    (9_223_372_036_854_800_414, 13, 9_223_372_036_854_778_293),
    (9_223_372_036_854_778_293, 5, 9_223_372_036_854_778_292),
    (9_223_372_036_854_778_292, 7, 9_223_372_036_854_778_290),
    (9_223_372_036_854_778_290, 7, 0),
];
/// Node 2483 of the asks map.
const ASKS_NODE_2483: &str = concat!(
    "036f5fcf000000000080a13b37134e0000bd52cf0000000000401c0567484e0000a746cf00000000",
    "00407959cc864e0000041e60000000000080b509000000000080b409000000000080b20900000000",
    "0080",
);
/// Node 9223372036854800414 of the asks map.
const ASKS_NODE_9223372036854800414: &str = concat!(
    "0d5588fb0300000000c0daa847262b0000e70700000000000023dc09000000000001000001d0905f",
    "3ee53950206b88fb030000000000f6075b262b00008807000000000000df52400000000000000190",
    "f70954a201000000006f88fb030000000080c673d0262b0000dc080000000000003cdd0c00000000",
    "00000172f90954a201000000006c88fb030000000080ac8e352f2b000001000000000000007b5c06",
    "3f00000000000000005388fb0300000000003fd43c2f2b00000100000000000000a029063f000000",
    "00000000001687fb030000000000cbb57d3f2b000001000000000000008bf2473f00000000000000",
    "001888fb030000000080feaa28462b00005e05000000000000b4640f00000000000001ff561354a2",
    "0100000001ca01000059000001f487fb030000000080d6ab16482b000001000000000000009e2cb4",
    "3e00000000000000008e64cf000000000000445c5d094e0000fb00000000000000af360000000000",
    "0001000001f354a60012a10100ca67cf0000000000c0400ad9094e0000fb00000000000000af3600",
    "000000000001000001f82b7a0412a101001860cf0000000000c0b401e80c4e0000fb000000000000",
    "00ad3600000000000001000001f0f394fa11a10100ec66cf000000000080b739b50d4e0000fb0000",
    "0000000000ac3600000000000001000001f65c800312a101006f5fcf000000000080a13b37134e00",
    "00fb00000000000000a83600000000000001000001edc4baf911a10100b509000000000080",
);
/// Node 9223372036854778293 of the asks map.
const ASKS_NODE_9223372036854778293: &str = concat!(
    "05075ccf0000000000c04671cd164e0000fb00000000000000a63600000000000001000001e96d73",
    "f511a101008b57cf0000000000c05dd5d4164e0000fb00000000000000a636000000000000010000",
    "01df4938f011a101004657cf000000000080b6697d204e0000fb000000000000009f360000000000",
    "0001000001dd72e1ef11a101004c55cf0000000000c09cd77c2d4e0000fb00000000000000963600",
    "000000000001000001db8784ed11a10100a152cf000000000080d130d3424e0000fb000000000000",
    "00873600000000000001000001d99786ea11a10100b409000000000080",
);
/// Node 9223372036854778292 of the asks map.
const ASKS_NODE_9223372036854778292: &str = concat!(
    "075e50cf000000000080139daa494e0000fb00000000000000823600000000000001000001d76dc6",
    "e711a10100034dcf000000000080a1cb10544e0000fb000000000000007b36000000000000010000",
    "01d4b4d7e311a101000d58cf000000000000638c82624e0000fb00000000000000ac360000000000",
    "0001000001e175def011a10100e74bcf000000000000de4a8e634e0000fb00000000000000703600",
    "000000000001000001d15d76e211a10100274bcf000000000080ec2d97664e0000fb000000000000",
    "006e3600000000000001000001cfe48ce111a10100e247cf000000000040fee1117a4e0000fb0000",
    "0000000000613600000000000001000001cce35fdd11a101001047cf0000000000008c56eb834e00",
    "00fb000000000000005a3600000000000001000001ca416adc11a10100b209000000000080",
);
/// Node 9223372036854778290 of the asks map.
const ASKS_NODE_9223372036854778290: &str = concat!(
    "071946cf000000000000d7f232914e0000fb00000000000000513600000000000001000001c70131",
    "db11a10100f33ccf000000000080fe36da994e0000fb000000000000004b36000000000000010000",
    "01bc0c8ed011a10100613ccf000000000080cec487b14e0000fb000000000000003a360000000000",
    "0001000001b732cfcf11a10100003acf0000000000401672eac14e0000fb000000000000002f3600",
    "000000000001000001b4a5ddcc11a10100d12ecf0000000000c06eb8e2cd4e0000fb000000000000",
    "00273600000000000001000001a9b167be11a101004532ab000000000040b33374604f0000fb0000",
    "000000000049880200000000000100000101be993ae8a001003957f80300000000007a1e4b6c3d0e",
    "00be060000000000004727351b00000000000000000000000000000000",
);
/// Each node of the asks map: its ID, its field object's version, its value's
/// type, and its value's bytes.
const ASKS_NODES: [(u64, u64, &str, &str); 5] = [
    (
        2_483,
        1_130_139_272,
        "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Branch",
        ASKS_NODE_2483,
    ),
    (
        9_223_372_036_854_800_414,
        1_134_388_741,
        "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Leaf<0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::orderbook::Order>",
        ASKS_NODE_9223372036854800414,
    ),
    (
        9_223_372_036_854_778_293,
        1_047_599_847,
        "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Leaf<0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::orderbook::Order>",
        ASKS_NODE_9223372036854778293,
    ),
    (
        9_223_372_036_854_778_292,
        1_047_596_931,
        "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Leaf<0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::orderbook::Order>",
        ASKS_NODE_9223372036854778292,
    ),
    (
        9_223_372_036_854_778_290,
        1_133_761_539,
        "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Leaf<0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::orderbook::Order>",
        ASKS_NODE_9223372036854778290,
    ),
];
/// The asks in map order: order ID, account, size, reduce-only, expiration,
/// client order ID. None was placed through an integrator.
const ASKS_ORDERS: [ExpectedOrder; 32] = [
    (
        875_176_460_700_816_551_943_602_242_816_085,
        2_023,
        646_179,
        true,
        None,
        Some(2_328_424_664_107_290_832),
    ),
    (
        875_182_455_892_640_507_547_877_442_816_107,
        1_928,
        4_215_519,
        false,
        Some(1_796_706_269_072),
        None,
    ),
    (
        875_218_795_978_465_715_364_560_962_816_111,
        2_268,
        843_068,
        false,
        Some(1_796_706_269_554),
        None,
    ),
    (
        875_883_911_782_787_386_957_627_458_816_108,
        1,
        1_057_381_499,
        false,
        None,
        None,
    ),
    (
        875_886_162_285_564_379_522_924_610_816_083,
        1,
        1_057_368_480,
        false,
        None,
        None,
    ),
    (
        877_173_892_595_861_895_902_134_338_815_766,
        1,
        1_061_679_755,
        false,
        None,
        None,
    ),
    (
        877_702_170_452_644_790_041_313_346_816_024,
        1_374,
        1_008_820,
        false,
        Some(1_796_706_883_327),
        Some(72_057_976_290_017_738),
    ),
    (
        877_855_057_067_527_694_805_106_754_815_988,
        1,
        1_051_995_294,
        false,
        None,
        None,
    ),
    (
        1_582_769_896_195_668_382_578_638_861_591_694,
        251,
        13_999,
        true,
        None,
        Some(458_573_669_094_643),
    ),
    (
        1_582_808_173_189_621_329_898_242_061_592_522,
        251,
        13_999,
        true,
        None,
        Some(458_573_733_309_432),
    ),
    (
        1_583_050_489_619_773_578_568_269_837_590_552,
        251,
        13_997,
        true,
        None,
        Some(458_573_567_292_400),
    ),
    (
        1_583_114_001_759_619_360_554_483_725_592_300,
        251,
        13_996,
        true,
        None,
        Some(458_573_716_937_974),
    ),
    (
        1_583_550_377_937_427_033_707_511_821_590_383,
        251,
        13_992,
        true,
        None,
        Some(458_573_552_993_517),
    ),
    (
        1_583_834_550_029_882_529_350_156_301_589_511,
        251,
        13_990,
        true,
        None,
        Some(458_573_481_209_321),
    ),
    (
        1_583_836_837_426_147_669_334_556_685_588_363,
        251,
        13_990,
        true,
        None,
        Some(458_573_393_447_391),
    ),
    (
        1_584_602_063_710_557_362_664_243_213_588_294,
        251,
        13_983,
        true,
        None,
        Some(458_573_387_756_253),
    ),
    (
        1_585_631_853_198_472_198_383_206_413_587_788,
        251,
        13_974,
        true,
        None,
        Some(458_573_348_112_347),
    ),
    (
        1_587_322_368_165_619_162_821_951_501_587_105,
        251,
        13_959,
        true,
        None,
        Some(458_573_297_915_865),
    ),
    (
        1_587_864_407_293_481_044_286_636_045_586_526,
        251,
        13_954,
        true,
        None,
        Some(458_573_251_767_767),
    ),
    (
        1_588_688_312_670_789_207_700_013_069_585_667,
        251,
        13_947,
        true,
        None,
        Some(458_573_185_791_188),
    ),
    (
        1_589_832_711_779_634_000_863_166_477_588_493,
        251,
        13_996,
        true,
        None,
        Some(458_573_404_337_633),
    ),
    (
        1_589_915_574_554_013_104_169_025_549_585_383,
        251,
        13_936,
        true,
        None,
        Some(458_573_162_634_705),
    ),
    (
        1_590_156_009_416_269_834_464_788_493_585_191,
        251,
        13_934,
        true,
        None,
        Some(458_573_147_333_839),
    ),
    (
        1_591_699_319_365_708_596_681_637_901_584_354,
        251,
        13_921,
        true,
        None,
        Some(458_573_077_275_596),
    ),
    (
        1_592_479_671_980_258_731_843_649_549_584_144,
        251,
        13_914,
        true,
        None,
        Some(458_573_061_177_802),
    ),
    (
        1_593_531_800_475_246_829_829_619_725_583_897,
        251,
        13_905,
        true,
        None,
        Some(458_573_040_648_647),
    ),
    (
        1_594_217_392_165_490_319_024_979_981_581_555,
        251,
        13_899,
        true,
        None,
        Some(458_572_862_196_924),
    ),
    (
        1_596_093_352_250_810_285_586_120_717_581_409,
        251,
        13_882,
        true,
        None,
        Some(458_572_849_689_271),
    ),
    (
        1_597_391_541_864_997_595_281_096_717_580_800,
        251,
        13_871,
        true,
        None,
        Some(458_572_800_304_564),
    ),
    (
        1_598_339_888_977_827_003_329_675_277_577_937,
        251,
        13_863,
        true,
        None,
        Some(458_572_557_693_353),
    ),
    (
        1_609_952_225_052_691_608_329_256_971_219_525,
        251,
        165_961,
        true,
        None,
        Some(458_394_252_721_665),
    ),
    (
        73_937_962_895_081_519_143_976_960_066_606_905,
        1_726,
        456_468_295,
        false,
        None,
        None,
    ),
];

const BIDS_MAP_TYPE: &str = "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Map<0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::orderbook::Order>";
/// The bids map object's contents.
const BIDS_MAP: &str = concat!(
    "3888403b3af3d8f33dedc04cbb9e3d0d3a31e011a5e78deb15b4b65dc5659c340f00000000000000",
    "51940000000000003e8e0000000000803e8e00000000008005000000000000000d00000000000000",
    "140000000000000005000000000000000d000000000000001400000000000000",
);
const BIDS_MAP_ID: &str = "0x3888403b3af3d8f33dedc04cbb9e3d0d3a31e011a5e78deb15b4b65dc5659c34";
const BIDS_MAP_VERSION: u64 = 1_134_388_732;
const BIDS_SIZE: u64 = 15;
const BIDS_ROOT: u64 = 9_223_372_036_854_812_222;
const BIDS_FIRST: u64 = 9_223_372_036_854_812_222;
/// Each leaf of the bids map in key order: its node ID, how many orders it
/// holds, and the node ID it links to.
const BIDS_LEAVES: [(u64, usize, u64); 1] = [(9_223_372_036_854_812_222, 15, 0)];
/// Node 9223372036854812222 of the bids map.
const BIDS_NODE_9223372036854812222: &str = concat!(
    "0f6d88fb0300000000bfe92ce1dcd4ffff0100000000000000965a000000000000000000006e88fb",
    "03000000007ff689e1dfd4ffffdc080000000000003cdf0c0000000000000172f90954a201000000",
    "006a88fb03000000007f89284be0d4ffff8807000000000000ca5c400000000000000190f70954a2",
    "01000000002c88fb03000000003fe13bb3e3d4ffffe70700000000000051e8a00000000000000000",
    "0173c94a22a4d4664b4688fb0300000000bf158083e8d4ffff0100000000000000ff7f055e000000",
    "00000000000188fb0300000000ff4c7ecaead4ffff010000000000000064d5045e00000000000000",
    "00e087fb0300000000fff2bd12efd4ffff01000000000000008433ff5d00000000000000006e87fb",
    "03000000003f198841efd4ffff010000000000000080fa5d5e00000000000000001988fb03000000",
    "007f119435fdd4ffff5e05000000000000d07c0f00000000000001ff561354a20100000001cb0100",
    "0059000001e993dc0300000000ff1fb59adcd6ffffe1080000000000005158510100000000000000",
    "00c77adc0300000000ffe9704460d8ffffe108000000000000c03c5e0100000000000000003989dc",
    "0300000000ff819ee881d9ffffe1080000000000002688680100000000000000003f71fb03000000",
    "00fff7e25b2adbffff080700000000000000c2eb0b00000000000000006bd2dd0300000000ffbf5f",
    "d14cdbffffe108000000000000fe22200100000000000000007b8e9c0300000000ff07883013dcff",
    "ff9a00000000000000f6448e0000000000000000000000000000000000",
);
/// Each node of the bids map: its ID, its field object's version, its value's
/// type, and its value's bytes.
const BIDS_NODES: [(u64, u64, &str, &str); 1] = [(
    9_223_372_036_854_812_222,
    1_134_388_741,
    "0xf453864f39b7c6122551f665d4fe961b8625853cf89bcae55be4b3b99e848126::ordered_map::Leaf<0x3ec740df8428aa9c93aaef7f8cc1542ac3194fd014826b51bfe245346d64efc7::orderbook::Order>",
    BIDS_NODE_9223372036854812222,
)];
/// The bids in map order: order ID, account, size, reduce-only, expiration,
/// client order ID. None was placed through an integrator.
const BIDS_ORDERS: [ExpectedOrder; 15] = [
    (
        340_281_491_994_800_079_708_614_535_185_069_475_949,
        1,
        23_190,
        false,
        None,
        None,
    ),
    (
        340_281_492_232_597_057_562_804_365_066_925_475_950,
        2_268,
        843_580,
        false,
        Some(1_796_706_269_554),
        None,
    ),
    (
        340_281_492_265_284_688_061_417_690_530_477_475_946,
        1_928,
        4_218_058,
        false,
        Some(1_796_706_269_072),
        None,
    ),
    (
        340_281_492_535_179_000_603_862_140_224_173_475_884,
        2_023,
        10_545_233,
        false,
        None,
        Some(5_433_263_801_884_133_747),
    ),
    (
        340_281_492_916_546_987_583_733_410_333_357_475_910,
        1,
        1_577_418_751,
        false,
        None,
        None,
    ),
    (
        340_281_493_096_974_591_368_686_534_689_453_475_841,
        1,
        1_577_375_076,
        false,
        None,
        None,
    ),
    (
        340_281_493_436_247_108_372_352_608_010_925_475_808,
        1,
        1_577_005_956,
        false,
        None,
        None,
    ),
    (
        340_281_493_450_727_802_470_214_606_029_485_475_694,
        1,
        1_583_217_280,
        false,
        None,
        None,
    ),
    (
        340_281_494_556_222_728_063_554_324_824_749_475_865,
        1_374,
        1_014_992,
        false,
        Some(1_796_706_883_327),
        Some(72_057_976_290_017_739),
    ),
    (
        340_281_532_537_810_521_414_489_168_446_123_447_273,
        2_273,
        22_108_241,
        false,
        None,
        None,
    ),
    (
        340_281_563_251_639_404_140_892_609_086_123_440_839,
        2_273,
        22_953_152,
        false,
        None,
        None,
    ),
    (
        340_281_586_199_389_031_835_574_819_390_123_444_537,
        2_273,
        23_627_814,
        false,
        None,
        None,
    ),
    (
        340_281_619_827_803_478_208_087_415_358_125_470_015,
        1_800,
        200_000_000,
        false,
        None,
        None,
    ),
    (
        340_281_622_557_921_601_117_101_054_526_123_528_811,
        2_273,
        18_883_326,
        false,
        None,
        None,
    ),
    (
        340_281_638_274_547_551_917_639_031_358_119_251_579,
        154,
        9_323_766,
        false,
        None,
        None,
    ),
];

/// The size resting at the best ask and at the best bid, summed by the script.
const BEST_ASK_LEVEL: (u64, u128) = (47_443_411_000_000, 646_179);
const BEST_BID_LEVEL: (u64, u128) = (47_429_841_000_000, 23_190);
const ASK_LEVELS: usize = 32;
const BID_LEVELS: usize = 15;
