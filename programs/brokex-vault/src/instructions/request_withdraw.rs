use anchor_lang::prelude::*;
use anchor_spl::token::{self, Transfer};

use crate::error::ErrorCode;
use crate::vault_math;
use super::lp_nav;
use crate::RequestWithdraw;

pub fn request_withdraw_handler(ctx: Context<RequestWithdraw>, shares: u64) -> Result<()> {
    require!(shares > 0, ErrorCode::ZeroAmount);
    require!(!ctx.accounts.vault_state.paused, ErrorCode::Paused);

    let vault_state = &mut ctx.accounts.vault_state;
    vault_math::require_lp_nav_synced_in_current_slot(vault_state.last_pnl_sync_slot)?;
    require_keys_eq!(
        ctx.accounts.lp_mint.key(),
        vault_state.lp_mint,
        ErrorCode::InvalidVaultValue
    );

    let vault_balance = ctx.accounts.vault_token.amount;
    let supply = ctx.accounts.lp_mint.supply;
    let pnl = vault_state.reported_unrealized_pnl;

    let usdc_reserved = lp_nav::usdc_for_withdraw(shares, vault_balance, supply, pnl)?;

    token::transfer(
        CpiContext::new(
            ctx.accounts.token_program.key(),
            Transfer {
                from: ctx.accounts.user_lp.to_account_info(),
                to: ctx.accounts.lp_escrow.to_account_info(),
                authority: ctx.accounts.user.to_account_info(),
            },
        ),
        shares,
    )?;

    let request_id = vault_state.next_withdraw_request_id;
    vault_state.next_withdraw_request_id = request_id
        .checked_add(1)
        .ok_or(ErrorCode::InvalidVaultValue)?;
    vault_state.pending_withdraw_shares = vault_state
        .pending_withdraw_shares
        .checked_add(shares)
        .ok_or(ErrorCode::InvalidVaultValue)?;
    vault_state.pending_withdraw_capital = vault_state
        .pending_withdraw_capital
        .checked_add(usdc_reserved)
        .ok_or(ErrorCode::InvalidVaultValue)?;

    let now = Clock::get()?.unix_timestamp;
    let request = &mut ctx.accounts.withdraw_request;
    request.id = request_id;
    request.owner = ctx.accounts.user.key();
    request.shares_requested = shares;
    request.shares_remaining = shares;
    request.usdc_reserved = usdc_reserved;
    request.created_at = now;
    request.completed = false;
    request.bump = ctx.bumps.withdraw_request;

    ctx.accounts.user_active_withdraw.request_id = request_id;
    ctx.accounts.user_active_withdraw.bump = ctx.bumps.user_active_withdraw;

    Ok(())
}
