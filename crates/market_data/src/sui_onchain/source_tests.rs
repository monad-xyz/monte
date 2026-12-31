use super::*;
use crate::sui_onchain::test_chain::{FakeChain, Frame};
use monte_venues::sui::chain::AftermathExecutedFeed;

const STALL: Duration = Duration::from_secs(30);

fn chain(frames: Vec<Frame>) -> FakeChain {
    FakeChain::new(1).with_frames(frames)
}

/// Read `count` checkpoints' sequence numbers.
async fn take(follower: &mut Follower<'_, FakeChain>, count: usize) -> Vec<u64> {
    let mut sequences = Vec::with_capacity(count);
    for _ in 0..count {
        sequences.push(follower.next().await.unwrap().sequence);
    }
    sequences
}

#[tokio::test]
async fn a_range_comes_back_in_order_with_a_bounded_number_of_requests_in_flight() {
    let mut chain = chain(Vec::new());
    chain.in_flight = 3;
    let checkpoints = chain.checkpoints(100, 139).await.unwrap();
    let sequences: Vec<_> = checkpoints
        .iter()
        .map(|checkpoint| checkpoint.sequence)
        .collect();
    assert_eq!(sequences, (100..=139).collect::<Vec<_>>());
    assert_eq!(
        chain.peak.get(),
        3,
        "as many in flight as allowed, and no more"
    );
    let mut fetched = chain.fetched.borrow().clone();
    fetched.sort_unstable();
    assert_eq!(fetched, sequences, "each checkpoint asked for once");

    chain.in_flight = 1;
    chain.peak.set(0);
    chain.checkpoints(200, 209).await.unwrap();
    assert_eq!(chain.peak.get(), 1);
}

#[tokio::test]
async fn a_checkpoint_the_node_does_not_have_fails_the_range() {
    let chain = chain(Vec::new());
    chain.have.set(104);
    let error = chain.checkpoints(100, 109).await.unwrap_err().to_string();
    assert!(error.contains("checkpoint 105 not found"), "{error}");
}

/// A subscription starts wherever the chain is, not at the cursor. The
/// checkpoints between are fetched first, and that is not a gap.
#[tokio::test]
async fn following_joins_the_cursor_to_the_subscriptions_first_checkpoint() {
    let chain = chain(vec![Frame::Range(105..=108), Frame::Hang]);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    assert_eq!(
        take(&mut follower, 9).await,
        (100..=108).collect::<Vec<_>>()
    );
    assert_eq!(*chain.fetched.borrow(), [100, 101, 102, 103, 104]);
    assert_eq!(
        follower.stats(),
        FollowStats {
            streamed: 4,
            joined: 5,
            ..FollowStats::default()
        }
    );
}

/// The subscription skips sequence numbers mid-stream. The follower fetches
/// each one by number and hands it out before the checkpoint that followed
/// the gap, so nothing is out of order and nothing is missing.
#[tokio::test]
async fn a_gap_in_the_subscription_is_repaired_before_going_on() {
    let chain = chain(vec![
        Frame::Range(100..=102),
        Frame::Range(106..=107),
        Frame::Range(109..=110),
        Frame::Hang,
    ]);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    assert_eq!(
        take(&mut follower, 11).await,
        (100..=110).collect::<Vec<_>>()
    );
    assert_eq!(*chain.fetched.borrow(), [103, 104, 105, 108]);
    assert_eq!(
        follower.stats(),
        FollowStats {
            streamed: 7,
            gaps: 2,
            repaired: 4,
            ..FollowStats::default()
        }
    );
}

/// A gap longer than one repair request is read a chunk at a time, each
/// handed out before the next is fetched.
#[tokio::test]
async fn a_long_gap_is_repaired_in_chunks() {
    let last = 100 + 3 * REPAIR_CHUNK;
    let chain = chain(vec![
        Frame::Range(100..=100),
        Frame::Range(last..=last),
        Frame::Hang,
    ]);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    assert_eq!(take(&mut follower, 2).await, [100, 101]);
    assert_eq!(
        chain.fetched.borrow().len() as u64,
        REPAIR_CHUNK,
        "one chunk fetched to hand out the first skipped checkpoint"
    );
    let rest = (last - 101) as usize;
    assert_eq!(
        take(&mut follower, rest).await,
        (102..=last).collect::<Vec<_>>()
    );
    assert_eq!(
        follower.stats(),
        FollowStats {
            streamed: 2,
            gaps: 1,
            repaired: 3 * REPAIR_CHUNK - 1,
            ..FollowStats::default()
        }
    );
}

/// A node may resend a checkpoint, and a subscription that starts behind the
/// cursor delivers ones already recorded. Neither is handed out twice.
#[tokio::test]
async fn a_checkpoint_already_handed_out_is_dropped() {
    let chain = chain(vec![
        Frame::Range(97..=101),
        Frame::Range(101..=103),
        Frame::Hang,
    ]);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    assert_eq!(take(&mut follower, 4).await, [100, 101, 102, 103]);
    assert!(chain.fetched.borrow().is_empty());
    assert_eq!(
        follower.stats(),
        FollowStats {
            streamed: 4,
            repeated: 4,
            ..FollowStats::default()
        }
    );
}

/// A recorder must exit when the connection it records from ends, so its
/// service manager restarts it.
#[tokio::test]
async fn the_subscription_ending_is_an_error() {
    let chain = chain(vec![Frame::Range(100..=101)]);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    assert_eq!(take(&mut follower, 2).await, [100, 101]);
    let error = follower.next().await.unwrap_err().to_string();
    assert_eq!(
        error,
        "the checkpoint subscription ended before checkpoint 102"
    );
}

#[tokio::test]
async fn the_subscription_failing_is_an_error() {
    let chain = chain(vec![
        Frame::Range(100..=100),
        Frame::Fail("connection reset"),
    ]);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    assert_eq!(take(&mut follower, 1).await, [100]);
    let error = format!("{:#}", follower.next().await.unwrap_err());
    assert!(
        error.contains("failed waiting for checkpoint 101") && error.contains("connection reset"),
        "{error}"
    );
}

/// A connection that stays open and delivers nothing records nothing while
/// looking alive. The chain finalizes several checkpoints a second, so
/// silence means the subscription is dead.
#[tokio::test]
async fn a_subscription_that_goes_silent_is_an_error() {
    let chain = chain(vec![Frame::Range(100..=100), Frame::Hang]);
    let mut follower = Follower::start(&chain, 100, Duration::from_millis(20))
        .await
        .unwrap();
    assert_eq!(take(&mut follower, 1).await, [100]);
    let error = follower.next().await.unwrap_err().to_string();
    assert!(
        error.contains("delivered nothing for 20ms while waiting for checkpoint 101"),
        "{error}"
    );
}

/// A gap that cannot be repaired stops the follower rather than being
/// skipped: here the node does not have the missing checkpoint.
#[tokio::test]
async fn a_gap_that_cannot_be_repaired_is_an_error() {
    let chain = chain(vec![
        Frame::Range(100..=100),
        Frame::Range(104..=104),
        Frame::Hang,
    ]);
    chain.have.set(101);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    assert_eq!(take(&mut follower, 1).await, [100]);
    let error = format!("{:#}", follower.next().await.unwrap_err());
    assert!(
        error.contains("fetching the skipped checkpoints 101..=103")
            && error.contains("checkpoint 102 not found"),
        "{error}"
    );
}

#[tokio::test]
async fn requests_in_flight_are_bounded_by_configuration() {
    let feed = CheckpointFeed::connect("http://127.0.0.1:1").unwrap();
    let source = GrpcCheckpointSource::new(feed.clone());
    assert_eq!(source.in_flight(), DEFAULT_IN_FLIGHT);
    assert_eq!(
        GrpcCheckpointSource::new(feed.clone())
            .with_in_flight(3)
            .unwrap()
            .in_flight(),
        3
    );
    for refused in [0, MAX_IN_FLIGHT + 1] {
        assert!(
            GrpcCheckpointSource::new(feed.clone())
                .with_in_flight(refused)
                .is_err()
        );
    }
}

/// The executed-finality feed plugs in as the subscription. Until it exists
/// it refuses to subscribe, which is not a failure to retry.
#[tokio::test]
async fn a_feed_that_is_not_available_yet_fails_without_retrying() {
    let feed = CheckpointFeed::connect("http://127.0.0.1:1").unwrap();
    let source = GrpcCheckpointSource::with_subscription(feed, AftermathExecutedFeed::default());
    let Err(error) = source.subscribe().await else {
        panic!("a feed that does not exist yet must not subscribe");
    };
    assert!(
        format!("{error:#}").contains("executed-finality feed is not yet available"),
        "{error:#}"
    );
    assert_eq!(source.retries(), 0);
}

/// Read the next checkpoint's sequence number, and whether the follower
/// counts itself caught up once it is handed out.
async fn step(follower: &mut Follower<'_, FakeChain>) -> (u64, bool) {
    let sequence = follower.next().await.unwrap().sequence;
    (sequence, follower.caught_up())
}

/// The subscription opens ten checkpoints past the resume point and keeps
/// delivering while those ten are fetched, skipping two on the way. The
/// frames that arrive meanwhile are held, the skipped two fetched in their
/// turn, and every checkpoint comes out once, in order. The follower is
/// caught up only at the first frame it reads as it arrives with nothing
/// held.
#[tokio::test]
async fn the_subscription_is_held_while_the_checkpoints_before_it_are_fetched() {
    let chain = chain(vec![
        Frame::Range(110..=112),
        Frame::Range(115..=118),
        Frame::After(114),
        Frame::Range(119..=119),
        Frame::Hang,
    ]);
    let mut follower = Follower::start(&chain, 100, STALL).await.unwrap();
    let mut steps = Vec::new();
    for _ in 100..=119 {
        steps.push(step(&mut follower).await);
    }
    let expected: Vec<_> = (100..=119)
        .map(|sequence| (sequence, sequence == 119))
        .collect();
    assert_eq!(steps, expected);
    let fetched: Vec<_> = (100..=109).chain(113..=114).collect();
    assert_eq!(*chain.fetched.borrow(), fetched);
    assert_eq!(
        follower.peak_held(),
        7,
        "110 read first, then 111, 112, and 115..=118 while 100..=109 were fetched"
    );
    assert_eq!(
        follower.stats(),
        FollowStats {
            streamed: 8,
            joined: 10,
            gaps: 1,
            repaired: 2,
            ..FollowStats::default()
        }
    );
}

/// The subscription ends, or fails, while the follower is fetching. What it
/// already delivered is handed out first, then the error, naming the
/// checkpoint the follower was waiting for when it reported it.
#[tokio::test]
async fn a_subscription_that_ends_during_a_fetch_hands_out_what_it_delivered_then_fails() {
    let ending = chain(vec![Frame::Range(105..=106)]);
    let mut follower = Follower::start(&ending, 100, STALL).await.unwrap();
    assert_eq!(
        take(&mut follower, 7).await,
        (100..=106).collect::<Vec<_>>()
    );
    let error = follower.next().await.unwrap_err().to_string();
    assert_eq!(
        error,
        "the checkpoint subscription ended before checkpoint 107"
    );
    assert_eq!(
        follower.stats(),
        FollowStats {
            streamed: 2,
            joined: 5,
            ..FollowStats::default()
        }
    );

    let failing = chain(vec![
        Frame::Range(100..=100),
        Frame::Range(103..=103),
        Frame::Fail("connection reset"),
    ]);
    let mut follower = Follower::start(&failing, 100, STALL).await.unwrap();
    assert_eq!(take(&mut follower, 4).await, [100, 101, 102, 103]);
    let error = format!("{:#}", follower.next().await.unwrap_err());
    assert!(
        error.contains("failed waiting for checkpoint 104") && error.contains("connection reset"),
        "{error}"
    );
}

/// A node that serves checkpoints by number more slowly than the
/// subscription delivers them fills the buffer. The follower fails, saying
/// so, rather than drop a frame and record a hole.
#[tokio::test]
async fn a_full_buffer_fails_the_follower_rather_than_dropping_frames() {
    let chain = chain(vec![Frame::Range(110..=200)]);
    let mut follower = Follower::start(&chain, 100, STALL)
        .await
        .unwrap()
        .with_capacity(3);
    let error = follower.next().await.unwrap_err().to_string();
    assert!(
        error.contains("buffer is full: it holds 3 subscription frames, from checkpoint 110, while checkpoint 100 is still being fetched"),
        "{error}"
    );
    assert_eq!(follower.peak_held(), 3);
}
