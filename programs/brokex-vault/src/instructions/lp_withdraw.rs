use anchor_lang::prelude::*;

use crate::LpWithdraw;
use crate::error::ErrorCode;

/// Instant LP withdraw is replaced by the queued `request_withdraw` / `process_withdrawals` flow.
pub fn lp_withdraw_handler(_ctx: Context<LpWithdraw>, _shares: u64, _min_usdc: u64) -> Result<()> {
    Err(error!(ErrorCode::InstantWithdrawDisabled))
}
