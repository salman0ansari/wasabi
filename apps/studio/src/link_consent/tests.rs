use super::*;
use std::{cell::Cell, fs};

fn stage() -> OwnedLinkWorkspace {
    OwnedLinkWorkspace::create().unwrap()
}

fn begin(controller: &mut Controller, workspace: &OwnedLinkWorkspace, now: Instant) -> Challenge {
    controller
        .begin(
            Origin::Foreground,
            workspace,
            Some(&workspace.capability()),
            now,
        )
        .unwrap()
}

struct Adapter<F = fn()> {
    validates: Vec<AttemptGeneration>,
    submits: Vec<AttemptGeneration>,
    permit: bool,
    fail_submit: bool,
    on_validate: F,
}
impl Adapter {
    fn approved() -> Self {
        Self {
            validates: vec![],
            submits: vec![],
            permit: true,
            fail_submit: false,
            on_validate: || {},
        }
    }
}
impl<F: FnMut()> ReviewedAdapter for Adapter<F> {
    type Validated = AttemptGeneration;

    fn validate(&mut self, generation: AttemptGeneration) -> Result<Self::Validated, Rejection> {
        self.validates.push(generation);
        (self.on_validate)();
        self.permit
            .then_some(generation)
            .ok_or(Rejection::UnverifiedLauncher)
    }

    fn submit(&mut self, validated: Self::Validated) -> Result<(), Rejection> {
        self.submits.push(validated);
        if self.fail_submit {
            Err(Rejection::StartFailed)
        } else {
            Ok(())
        }
    }
}

fn confirm(
    controller: &mut Controller,
    stage: &OwnedLinkWorkspace,
    challenge: &Challenge,
    now: Instant,
    adapter: &mut impl ReviewedAdapter,
) -> Result<(), Rejection> {
    controller.confirm(
        Origin::Foreground,
        stage,
        Some(&stage.capability()),
        challenge,
        || now,
        adapter,
    )
}

#[test]
fn existing_modes_cannot_open_or_confirm_even_a_genuine_offline_challenge() {
    let owner = stage();
    let mut mock = Controller::offline_probe(&owner).unwrap();
    let now = Instant::now();
    let genuine = begin(&mut mock, &owner, now);
    let mut adapter = Adapter::approved();
    for mode in [Launch::Normal, Launch::OfflineSqlite, Launch::ClosedFixture] {
        let mut existing = Controller::existing(mode);
        assert_eq!(existing.status(), Status::Disabled);
        assert!(matches!(
            existing.begin(Origin::Foreground, &owner, Some(&owner.capability()), now),
            Err(Rejection::Disabled)
        ));
        assert_eq!(
            confirm(&mut existing, &owner, &genuine, now, &mut adapter),
            Err(Rejection::Disabled)
        );
    }
    assert!(adapter.validates.is_empty() && adapter.submits.is_empty());
}

#[test]
fn startup_settings_and_page_load_never_begin_or_confirm_a_one_shot_request() {
    let owner = stage();
    let mut controller = Controller::offline_probe(&owner).unwrap();
    let now = Instant::now();
    let capability = owner.capability();
    for origin in [Origin::Startup, Origin::RestoredSettings, Origin::PageLoad] {
        assert!(matches!(
            controller.begin(origin, &owner, Some(&capability), now),
            Err(Rejection::NotForeground)
        ));
    }
    let pending = begin(&mut controller, &owner, now);
    let mut adapter = Adapter::approved();
    assert_eq!(controller.status(), Status::AwaitingConfirmation);
    assert!(matches!(
        controller.begin(Origin::Foreground, &owner, Some(&capability), now),
        Err(Rejection::AlreadyPending)
    ));
    for origin in [Origin::Startup, Origin::RestoredSettings, Origin::PageLoad] {
        assert_eq!(
            controller.confirm(
                origin,
                &owner,
                Some(&capability),
                &pending,
                || now,
                &mut adapter
            ),
            Err(Rejection::NotForeground)
        );
        assert!(adapter.validates.is_empty() && adapter.submits.is_empty());
    }
    assert_eq!(
        confirm(&mut controller, &owner, &pending, now, &mut adapter),
        Ok(())
    );
    assert_eq!(adapter.validates, vec![pending.0.generation]);
    assert_eq!(adapter.submits, adapter.validates);
    assert_eq!(controller.status(), Status::StartupRequested);
    assert_eq!(
        confirm(&mut controller, &owner, &pending, now, &mut adapter),
        Err(Rejection::Stale)
    );
    assert_eq!(adapter.submits.len(), 1);
}

#[test]
fn absent_foreign_or_dropped_scope_never_reaches_the_adapter() {
    let owner = stage();
    let other = stage();
    let dropped = stage();
    let dead = dropped.capability();
    dropped.close().unwrap();
    let own = owner.capability();
    let foreign = other.capability();
    let now = Instant::now();
    let mut controller = Controller::offline_probe(&owner).unwrap();
    let mut adapter = Adapter::approved();

    for (workspace, presented) in [
        (&owner, None),
        (&owner, Some(&foreign)),
        (&other, Some(&foreign)),
        (&owner, Some(&dead)),
    ] {
        assert!(matches!(
            controller.begin(Origin::Foreground, workspace, presented, now),
            Err(Rejection::Ownership)
        ));
        let pending = begin(&mut controller, &owner, now);
        assert_eq!(
            controller.confirm(
                Origin::Foreground,
                workspace,
                presented,
                &pending,
                || now,
                &mut adapter,
            ),
            Err(Rejection::Ownership)
        );
        assert_eq!(controller.status(), Status::Idle);
        assert_eq!(
            controller.confirm(
                Origin::Foreground,
                &owner,
                Some(&own),
                &pending,
                || now,
                &mut adapter
            ),
            Err(Rejection::Stale)
        );
    }
    assert!(adapter.validates.is_empty() && adapter.submits.is_empty());
}

#[test]
fn cancelled_expired_closed_and_other_window_challenges_cannot_submit() {
    let owner = stage();
    let mut a = Controller::offline_probe(&owner).unwrap();
    let mut b = Controller::offline_probe(&owner).unwrap();
    let now = Instant::now();
    let from_a = begin(&mut a, &owner, now);
    let from_b = begin(&mut b, &owner, now);
    assert_ne!(from_a.0.generation, from_b.0.generation);
    let mut adapter = Adapter::approved();
    assert_eq!(
        confirm(&mut a, &owner, &from_b, now, &mut adapter),
        Err(Rejection::Stale)
    );
    assert_eq!(a.status(), Status::AwaitingConfirmation);
    a.cancel(Origin::Foreground, &from_a, now).unwrap();
    assert_eq!(
        confirm(&mut a, &owner, &from_a, now, &mut adapter),
        Err(Rejection::Stale)
    );

    assert_eq!(
        confirm(&mut b, &owner, &from_b, now + CONFIRM_LIMIT, &mut adapter),
        Err(Rejection::Expired)
    );
    let pending = begin(&mut a, &owner, now);
    a.close();
    assert_eq!(
        confirm(&mut a, &owner, &pending, now, &mut adapter),
        Err(Rejection::Disabled)
    );
    assert!(adapter.validates.is_empty() && adapter.submits.is_empty());
}

#[test]
fn unverified_launcher_and_callback_failure_erase_intent_without_inventing_linked_state() {
    let owner = stage();
    let mut controller = Controller::offline_probe(&owner).unwrap();
    let now = Instant::now();
    let mut rejected = Adapter::approved();
    rejected.permit = false;
    let pending = begin(&mut controller, &owner, now);
    assert_eq!(
        confirm(&mut controller, &owner, &pending, now, &mut rejected),
        Err(Rejection::UnverifiedLauncher)
    );
    assert_eq!(controller.status(), Status::Idle);
    assert_eq!(rejected.validates.len(), 1);
    assert!(rejected.submits.is_empty());
    let mut failed = Adapter::approved();
    failed.fail_submit = true;
    assert_eq!(
        confirm(&mut controller, &owner, &pending, now, &mut failed),
        Err(Rejection::Stale)
    );
    let failed_attempt = begin(&mut controller, &owner, now);
    assert_eq!(
        confirm(&mut controller, &owner, &failed_attempt, now, &mut failed),
        Err(Rejection::StartFailed)
    );
    assert_eq!(controller.status(), Status::Idle);
    assert_eq!(failed.submits.len(), 1);

    let mut ok = Adapter::approved();
    let active = begin(&mut controller, &owner, now);
    confirm(&mut controller, &owner, &active, now, &mut ok).unwrap();
    assert_eq!(
        controller.fail_start(&failed_attempt),
        Err(Rejection::Stale)
    );
    assert_eq!(controller.status(), Status::StartupRequested);
    controller.fail_start(&active).unwrap();
    assert_eq!(controller.status(), Status::Idle);
    assert_eq!(
        confirm(&mut controller, &owner, &active, now, &mut ok),
        Err(Rejection::Stale)
    );
}

#[test]
fn validation_time_counts_and_generation_never_reuses_a_stale_epoch() {
    let owner = stage();
    let mut controller = Controller::offline_probe(&owner).unwrap();
    let now = Instant::now();
    let new_time = Cell::new(now);
    let pending = begin(&mut controller, &owner, now);
    let mut adapter = Adapter {
        validates: vec![],
        submits: vec![],
        permit: true,
        fail_submit: false,
        on_validate: || new_time.set(now + CONFIRM_LIMIT),
    };
    assert_eq!(
        controller.confirm(
            Origin::Foreground,
            &owner,
            Some(&owner.capability()),
            &pending,
            || new_time.get(),
            &mut adapter
        ),
        Err(Rejection::Expired)
    );
    assert_eq!(adapter.validates.len(), 1);
    assert!(adapter.submits.is_empty());
    assert_eq!(controller.status(), Status::Idle);

    let mut ready = Adapter::approved();
    let later = begin(&mut controller, &owner, now);
    assert!(later.0.generation != pending.0.generation);
    confirm(&mut controller, &owner, &later, now, &mut ready).unwrap();
    assert!(controller.expire(now + START_LIMIT));
    assert_eq!(controller.status(), Status::Idle);

    let isolated_counter = AtomicU64::new(u64::MAX - 1);
    assert_eq!(
        AttemptGeneration::next(&isolated_counter),
        Ok(AttemptGeneration(NonZeroU64::MAX)),
    );
    assert_eq!(
        AttemptGeneration::next(&isolated_counter),
        Err(Rejection::Exhausted)
    );
    assert_eq!(controller.status(), Status::Idle);
}

#[test]
fn physical_stage_is_rechecked_after_offline_validation_before_submission() {
    let owner = stage();
    let path = owner.test_path();
    let sibling = path.with_extension("offline-mock-identity-moved");
    let mut controller = Controller::offline_probe(&owner).unwrap();
    let now = Instant::now();
    let pending = begin(&mut controller, &owner, now);
    let mut mock = Adapter {
        validates: vec![],
        submits: vec![],
        permit: true,
        fail_submit: false,
        on_validate: || {
            fs::rename(&path, &sibling).unwrap();
            fs::create_dir(&path).unwrap();
            fs::write(path.join("other-profile-sentinel"), b"unchanged").unwrap();
        },
    };
    assert_eq!(
        confirm(&mut controller, &owner, &pending, now, &mut mock),
        Err(Rejection::Ownership)
    );
    assert_eq!(mock.validates.len(), 1);
    assert!(mock.submits.is_empty());
    assert_eq!(controller.status(), Status::Idle);
    assert!(owner.close().is_err());
    assert_eq!(
        fs::read(path.join("other-profile-sentinel")).unwrap(),
        b"unchanged"
    );
    fs::remove_file(path.join("other-profile-sentinel")).unwrap();
    fs::remove_dir(path).unwrap();
    fs::remove_dir(sibling).unwrap();
}
