use anchor_lang::prelude::*;

use crate::Initialize;
use crate::error::ErrorCode;
use crate::vault_math;

pub fn initialize_handler(ctx: Context<Initialize>) -> Result<()> {
    require!(
        ctx.accounts.core.key() != Pubkey::default(),
        ErrorCode::CoreNotSet
    );

    let bump = ctx.bumps.vault_state;
    let state = &mut ctx.accounts.vault_state;
    state.admin = ctx.accounts.admin.key();
    state.stable_mint = ctx.accounts.stable_mint.key();
    state.token_vault = ctx.accounts.vault_token.key();
    state.core = ctx.accounts.core.key();
    state.paused = false;
    state.bump = bump;
    state.total_locked_capital = 0;
    state.lp_mint = ctx.accounts.lp_mint.key();
    state.reported_unrealized_pnl = 0;
    state.last_pnl_sync_slot = vault_math::LP_NAV_NEVER_SYNCED;
    state.next_withdraw_request_id = 1;
    state.next_unfulfilled_withdraw_id = 1;
    state.pending_withdraw_shares = 0;
    state.pending_withdraw_capital = 0;
    state.lp_escrow = ctx.accounts.lp_escrow.key();

    Ok(())
}
