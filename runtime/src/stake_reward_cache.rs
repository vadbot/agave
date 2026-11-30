//! Fork-local, incrementally populated activation inputs for epoch rewards.
use {
    crate::{stake_account::StakeAccount, stake_history::StakeHistory},
    solana_clock::Epoch,
    solana_pubkey::Pubkey,
    solana_stake_history::StakeHistoryEntry,
    solana_stake_interface::state::{Delegation, StakeActivationStatus},
    std::sync::Arc,
};

pub(crate) type CachedStakeActivations = imbl::HashMap<Pubkey, StakeActivationStatus>;

type HistoryPrefix = Vec<(Epoch, StakeHistoryEntry)>;

#[derive(Debug, PartialEq, Eq)]
struct CacheKey {
    epoch: Epoch,
    new_rate_activation_epoch: Option<Epoch>,
    // Retain every entry, including its position and epoch. A digest would not
    // be sufficient for consensus-sensitive cache validation.
    history_prefix: HistoryPrefix,
}

fn history_prefix(epoch: Epoch, history: &solana_stake_history::StakeHistory) -> HistoryPrefix {
    history
        .iter()
        .filter(|item| item.epoch < epoch)
        .map(|item| (item.epoch, item.entry.clone()))
        .collect()
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StakeRewardCache {
    key: Option<Arc<CacheKey>>,
    activations: CachedStakeActivations,
    pending: imbl::HashMap<Pubkey, StakeAccount<Delegation>>,
}

impl StakeRewardCache {
    /// Compute at most `limit` accounts. Initialization shares the persistent
    /// delegation map, rather than walking or cloning all of its accounts.
    pub(crate) fn prepare(
        &mut self,
        epoch: Epoch,
        history: &StakeHistory,
        new_rate_activation_epoch: Option<Epoch>,
        delegations: &imbl::HashMap<Pubkey, StakeAccount<Delegation>>,
        limit: usize,
    ) -> usize {
        // Rewards observe history after the epoch-boundary insertion. Even
        // though activation only reads older epochs, insertion can evict the
        // oldest entry, which changes activation results.
        let mut reward_history = history.clone();
        reward_history.add(epoch, StakeHistoryEntry::default());
        let key = CacheKey {
            epoch,
            new_rate_activation_epoch,
            history_prefix: history_prefix(epoch, &reward_history),
        };
        if self.key.as_deref() != Some(&key) {
            self.key = Some(Arc::new(key));
            self.activations = CachedStakeActivations::default();
            self.pending = delegations.clone();
        }

        let mut computed = 0;
        while computed < limit {
            let Some(pubkey) = self.pending.keys().next().copied() else {
                break;
            };
            let account = self.pending.remove(&pubkey).expect("pending key exists");
            let activation = account.delegation().stake_activating_and_deactivating_v2(
                epoch,
                &reward_history,
                new_rate_activation_epoch,
            );
            self.activations.insert(pubkey, activation);
            computed += 1;
        }
        computed
    }

    /// All delegation writes, including deletions and newly created accounts,
    /// must pass through here before a subsequent prepare or snapshot.
    pub(crate) fn invalidate(
        &mut self,
        pubkey: &Pubkey,
        account: Option<&StakeAccount<Delegation>>,
    ) {
        self.activations.remove(pubkey);
        if self.key.is_some() {
            if let Some(account) = account {
                self.pending.insert(*pubkey, account.clone());
            } else {
                self.pending.remove(pubkey);
            }
        }
    }

    pub(crate) fn snapshot(
        &self,
        epoch: Epoch,
        history: &solana_stake_history::StakeHistory,
        new_rate_activation_epoch: Option<Epoch>,
    ) -> CachedStakeActivations {
        let Some(key) = self.key.as_deref() else {
            return CachedStakeActivations::default();
        };
        // This is the actual reward history, not a prospective history. Do
        // not insert an entry here: doing so could hide a missing eviction.
        if key.epoch == epoch
            && key.new_rate_activation_epoch == new_rate_activation_epoch
            && key.history_prefix == history_prefix(epoch, history)
        {
            self.activations.clone()
        } else {
            CachedStakeActivations::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        solana_account::{AccountSharedData, state_traits::StateMutWincode},
        solana_stake_history::MAX_ENTRIES,
        solana_stake_interface::{
            program,
            state::{Meta, Stake, StakeStateV2},
        },
    };

    fn account(stake: u64, activation_epoch: Epoch) -> StakeAccount<Delegation> {
        let mut account =
            AccountSharedData::new_with_data(1, vec![0; StakeStateV2::size_of()], &program::id());
        account
            .set_state(&StakeStateV2::Stake(
                Meta::default(),
                Stake {
                    delegation: Delegation {
                        stake,
                        activation_epoch,
                        ..Delegation::default()
                    },
                    ..Stake::default()
                },
                Default::default(),
            ))
            .unwrap();
        StakeAccount::try_from(account).unwrap()
    }

    fn delegations(count: usize) -> imbl::HashMap<Pubkey, StakeAccount<Delegation>> {
        (0..count)
            .map(|_| (Pubkey::new_unique(), account(100, Epoch::MAX)))
            .collect()
    }

    #[test]
    fn budget_and_cache_hits() {
        let history = StakeHistory::default();
        let accounts = delegations(7);
        let mut cache = StakeRewardCache::default();
        assert!(cache.snapshot(4, &history, None).is_empty());
        assert_eq!(cache.prepare(4, &history, None, &accounts, 0), 0);
        assert_eq!(cache.pending.len(), 7);
        assert_eq!(cache.prepare(4, &history, None, &accounts, 2), 2);
        assert_eq!(cache.snapshot(4, &history, None).len(), 2);
        assert_eq!(cache.pending.len(), 5);
        assert_eq!(cache.prepare(4, &history, None, &accounts, 3), 3);
        assert_eq!(cache.prepare(4, &history, None, &accounts, usize::MAX), 2);
        assert_eq!(cache.prepare(4, &history, None, &accounts, usize::MAX), 0);
        let snapshot = cache.snapshot(4, &history, None);
        assert_eq!(snapshot.len(), accounts.len());
        for (pubkey, account) in &accounts {
            assert_eq!(
                snapshot.get(pubkey),
                Some(
                    &account
                        .delegation()
                        .stake_activating_and_deactivating_v2(4, &history, None,)
                )
            );
        }
    }

    #[test]
    fn invalidation_deletion_and_fork_isolation() {
        let history = StakeHistory::default();
        let mut accounts = delegations(3);
        let mut cache = StakeRewardCache::default();
        cache.prepare(4, &history, None, &accounts, usize::MAX);
        let original = cache.snapshot(4, &history, None);
        let mut fork = cache.clone();
        let keys: Vec<_> = accounts.keys().copied().collect();
        let changed = account(999, Epoch::MAX);
        let mut mutation_fork = cache.clone();
        mutation_fork.invalidate(&keys[0], Some(&changed));
        assert!(
            !mutation_fork
                .snapshot(4, &history, None)
                .contains_key(&keys[0])
        );
        assert_eq!(mutation_fork.prepare(4, &history, None, &accounts, 1), 1);
        assert_eq!(
            mutation_fork.snapshot(4, &history, None)[&keys[0]].effective,
            999
        );
        assert_eq!(original[&keys[0]].effective, 100);
        accounts.insert(keys[0], changed.clone());
        fork.invalidate(&keys[0], Some(&changed));
        accounts.remove(&keys[1]);
        fork.invalidate(&keys[1], None);
        let inserted = Pubkey::new_unique();
        accounts.insert(inserted, changed.clone());
        fork.invalidate(&inserted, Some(&changed));
        assert_eq!(fork.snapshot(4, &history, None).len(), 1);
        assert_eq!(fork.prepare(4, &history, None, &accounts, 1), 1);
        // Delete both processed and still-pending accounts.
        fork.invalidate(&keys[0], None);
        fork.invalidate(&inserted, None);
        assert!(fork.pending.is_empty());
        assert_eq!(fork.snapshot(4, &history, None).len(), 1);
        assert_eq!(cache.snapshot(4, &history, None), original);

        let mut pending_fork = StakeRewardCache::default();
        pending_fork.prepare(4, &history, None, &accounts, 0);
        let mut sibling = pending_fork.clone();
        sibling.prepare(4, &history, None, &accounts, 1);
        assert_eq!(pending_fork.pending.len(), accounts.len());
        assert!(pending_fork.activations.is_empty());
    }

    #[test]
    fn key_mismatches_and_target_entry_ignored() {
        let mut history = StakeHistory::default();
        history.add(2, StakeHistoryEntry::with_effective(100));
        let accounts = delegations(2);
        let mut cache = StakeRewardCache::default();
        cache.prepare(3, &history, Some(2), &accounts, 2);
        assert!(cache.snapshot(4, &history, Some(2)).is_empty());
        assert!(cache.snapshot(3, &history, None).is_empty());
        let mut actual = history.clone();
        actual.add(3, StakeHistoryEntry::with_effective(999));
        assert_eq!(cache.snapshot(3, &actual, Some(2)).len(), 2);
        actual.add(2, StakeHistoryEntry::with_effective(101));
        assert!(cache.snapshot(3, &actual, Some(2)).is_empty());
        assert_eq!(cache.prepare(3, &actual, Some(2), &accounts, 1), 1);
        assert_eq!(cache.snapshot(3, &actual, Some(2)).len(), 1);
        assert_eq!(cache.prepare(3, &actual, None, &accounts, 1), 1);
        assert_eq!(cache.prepare(4, &actual, None, &accounts, 1), 1);
    }

    #[test]
    fn rollover_uses_evicted_history_and_rejects_untrimmed_snapshot() {
        let mut history = StakeHistory::default();
        for epoch in 0..MAX_ENTRIES as Epoch {
            history.add(
                epoch,
                StakeHistoryEntry::with_effective_and_activating(1, u64::MAX),
            );
        }
        let epoch = MAX_ENTRIES as Epoch;
        let pubkey = Pubkey::new_unique();
        let account = account(1_000_000, 0);
        let accounts = imbl::hashmap! {pubkey => account.clone()};
        let mut actual = history.clone();
        actual.add(epoch, StakeHistoryEntry::with_effective(123));
        assert_eq!(history.last().unwrap().epoch, 0);
        assert_eq!(actual.last().unwrap().epoch, 1);
        let expected = account
            .delegation()
            .stake_activating_and_deactivating_v2(epoch, &actual, None);
        assert_ne!(
            expected,
            account
                .delegation()
                .stake_activating_and_deactivating_v2(epoch, &history, None)
        );
        let mut cache = StakeRewardCache::default();
        assert_eq!(cache.prepare(epoch, &history, None, &accounts, 1), 1);
        assert!(cache.snapshot(epoch, &history, None).is_empty());
        assert_eq!(
            cache.snapshot(epoch, &actual, None).get(&pubkey),
            Some(&expected)
        );
        // Supplying already-inserted history does not evict another old entry.
        assert_eq!(cache.prepare(epoch, &actual, None, &accounts, 1), 0);
        actual.add(1, StakeHistoryEntry::with_effective(777));
        assert!(cache.snapshot(epoch, &actual, None).is_empty());
    }
}
