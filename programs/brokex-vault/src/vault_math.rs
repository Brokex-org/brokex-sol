use anchor_lang::prelude::*;

use crate::error::ErrorCode;

/// Vault has never received a merged-oracle NAV sync (`core_set_reported_unrealized_pnl`).
pub const LP_NAV_NEVER_SYNCED: u64 = u64::MAX;

/// `freeCapital = vaultBalance - totalLocked` (§25). Errors if locked exceeds balance.
pub fn free_capital(vault_balance: u64, total_locked: u64) -> Result<u64> {
    vault_balance
        .checked_sub(total_locked)
        .ok_or(error!(ErrorCode::InvariantViolation))
}

/// Capital available for new trades: `freeCapital - pendingWithdrawCapital`.
pub fn available_for_trading(
    vault_balance: u64,
    total_locked: u64,
    pending_withdraw_capital: u64,
) -> Result<u64> {
    let free = free_capital(vault_balance, total_locked)?;
    Ok(free.saturating_sub(pending_withdraw_capital))
}

/// Free USDC for LP withdrawal fulfillment: `freeCapital - pendingWithdrawCapital` reserved for queue.
pub fn lp_withdrawable_capital(
    vault_balance: u64,
    total_locked: u64,
    pending_withdraw_capital: u64,
) -> Result<u64> {
    available_for_trading(vault_balance, total_locked, pending_withdraw_capital)
}

/// LP deposit/withdraw must use NAV from a merged-oracle sync in the same slot (Extended MVP §26).
pub fn require_lp_nav_synced_in_current_slot(last_pnl_sync_slot: u64) -> Result<()> {
    let slot = Clock::get()?.slot;
    require!(
        last_pnl_sync_slot != LP_NAV_NEVER_SYNCED && last_pnl_sync_slot == slot,
        ErrorCode::StaleLpNav
    );
    Ok(())
}

/// Keep `vault_balance + reported` within `[-vault_balance, +vault_balance]` (symmetric vs vault USDC).
pub fn clamp_reported_unrealized_pnl(reported: i128, vault_balance: u64) -> i128 {
    if vault_balance == 0 {
        return 0;
    }
    let vb = vault_balance as i128;
    reported.max(-vb).min(vb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_capital_errors_when_locked_exceeds_balance() {
        assert!(free_capital(100, 101).is_err());
    }

    #[test]
    fn clamp_symmetric_to_vault_balance() {
        assert_eq!(clamp_reported_unrealized_pnl(-5_000, 1_000), -1_000);
        assert_eq!(clamp_reported_unrealized_pnl(5_000, 1_000), 1_000);
    }

    #[test]
    fn lp_nav_never_synced_constant() {
        assert_eq!(LP_NAV_NEVER_SYNCED, u64::MAX);
    }

    #[test]
    fn available_for_trading_subtracts_pending_reserve() {
        assert_eq!(available_for_trading(120_000, 90_000, 20_000).unwrap(), 10_000);
    }

    #[test]
    fn available_for_trading_saturates_at_zero_when_reserve_exceeds_free() {
        assert_eq!(available_for_trading(100, 50, 60).unwrap(), 0);
    }

    #[test]
    fn lp_withdrawable_matches_available_for_trading() {
        assert_eq!(
            lp_withdrawable_capital(50_000, 10_000, 5_000).unwrap(),
            available_for_trading(50_000, 10_000, 5_000).unwrap()
        );
    }
}
