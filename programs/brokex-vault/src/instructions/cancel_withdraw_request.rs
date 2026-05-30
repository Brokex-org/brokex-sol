use anchor_lang::prelude::*;
use anchor_spl::token::{self, Transfer};

use crate::error::ErrorCode;
use crate::CancelWithdrawRequest;

pub fn cancel_withdraw_request_handler(ctx: Context<CancelWithdrawRequest>) -> Result<()> {
    require!(!ctx.accounts.vault_state.paused, ErrorCode::Paused);

    let request = &mut ctx.accounts.withdraw_request;
    require!(!request.completed || request.shares_remaining > 0, ErrorCode::NoActiveWithdrawRequest);

    let shares = request.shares_remaining;
    let reserved = request.usdc_reserved;

    if shares > 0 {
        token::transfer(
            CpiContext::new_with_signer(
                ctx.accounts.token_program.key(),
                Transfer {
                    from: ctx.accounts.lp_escrow.to_account_info(),
                    to: ctx.accounts.user_lp.to_account_info(),
                    authority: ctx.accounts.vault_state.to_account_info(),
                },
                &[&[b"vault", &[ctx.accounts.vault_state.bump]]],
            ),
            shares,
        )?;

        let vault_state = &mut ctx.accounts.vault_state;
        vault_state.pending_withdraw_shares = vault_state
            .pending_withdraw_shares
            .checked_sub(shares)
            .ok_or(ErrorCode::InvalidVaultValue)?;
        vault_state.pending_withdraw_capital = vault_state
            .pending_withdraw_capital
            .checked_sub(reserved)
            .ok_or(ErrorCode::InvalidVaultValue)?;
    }

    request.shares_remaining = 0;
    request.usdc_reserved = 0;
    request.completed = true;

    let vault_state = &mut ctx.accounts.vault_state;
    if request.id == vault_state.next_unfulfilled_withdraw_id {
        vault_state.next_unfulfilled_withdraw_id = request
            .id
            .checked_add(1)
            .ok_or(ErrorCode::InvalidVaultValue)?;
    }

    Ok(())
}
