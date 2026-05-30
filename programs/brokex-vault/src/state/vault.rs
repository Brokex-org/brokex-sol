use anchor_lang::prelude::*;

/// Vault configuration and LP accounting (Extended MVP §§20–25).
///
/// `reported_unrealized_pnl` is set by Core via `core_set_reported_unrealized_pnl` after
/// `sync_vault_unrealized_pnl` (merged oracle §26 → uPnL §22). LP math uses
/// `vault_usdc_balance + reported_unrealized_pnl` for NAV (§21); LP deposit/withdraw require
/// `last_pnl_sync_slot == current slot` (bundle sync in the same transaction).
#[account]
#[derive(InitSpace)]
pub struct VaultState {
    pub admin: Pubkey,

    pub stable_mint: Pubkey,

    /// PDA-owned token account that holds vault USDC.
    pub token_vault: Pubkey,

    /// Core program authorized to settle against this vault.
    pub core: Pubkey,

    /// When set, vault instructions that should respect pause are disabled.
    pub paused: bool,

    /// Total capital locked across all assets (sum of `needLock` per asset per Extended MVP §§12–13).
    pub total_locked_capital: u64,

    /// PDA bump for the vault state account.
    pub bump: u8,

    /// SPL mint for LP shares (decimals match `stable_mint`; mint authority = vault PDA).
    pub lp_mint: Pubkey,

    /// Global unrealized PnL in raw stable units (signed). Must stay consistent with §22 once wired.
    pub reported_unrealized_pnl: i128,

    /// Slot of the last successful `core_set_reported_unrealized_pnl`; `u64::MAX` = never synced (LP blocked).
    pub last_pnl_sync_slot: u64,

    /// Monotonic counter; next request receives this id then increments.
    pub next_withdraw_request_id: u64,

    /// FIFO cursor — first request id not yet fully fulfilled.
    pub next_unfulfilled_withdraw_id: u64,

    /// Total LP shares escrowed across active withdrawal requests.
    pub pending_withdraw_shares: u64,

    /// USDC value reserved for pending withdrawals (reduces capital available for new trades).
    pub pending_withdraw_capital: u64,

    /// Vault-owned ATA holding escrowed LP shares during pending withdrawals.
    pub lp_escrow: Pubkey,
}

/// Global FIFO withdrawal queue entry (`["withdraw", id]`).
#[account]
#[derive(InitSpace)]
pub struct WithdrawalRequest {
    pub id: u64,
    pub owner: Pubkey,
    pub shares_requested: u64,
    pub shares_remaining: u64,
    /// Remaining USDC reserved for this request at queue time (released on fulfill/cancel).
    pub usdc_reserved: u64,
    pub created_at: i64,
    pub completed: bool,
    pub bump: u8,
}

/// Tracks a user's single active withdrawal request (`["withdraw_active", owner]`).
#[account]
#[derive(InitSpace)]
pub struct UserActiveWithdraw {
    pub request_id: u64,
    pub bump: u8,
}
