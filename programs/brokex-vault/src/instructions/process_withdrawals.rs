use anchor_lang::prelude::*;
use anchor_lang::system_program;
use anchor_spl::token::{self, Burn, Transfer};

use crate::error::ErrorCode;
use crate::state::{UserActiveWithdraw, WithdrawalRequest};
use crate::vault_math;
use super::lp_nav;
use crate::ProcessWithdrawals;

fn close_user_active_withdraw<'info>(
    user_active_info: &AccountInfo<'info>,
    owner_wallet: &AccountInfo<'info>,
    request: &WithdrawalRequest,
    program_id: &Pubkey,
) -> Result<()> {
    require_keys_eq!(owner_wallet.key(), request.owner, ErrorCode::NotOwner);

    let (expected_active, expected_bump) = Pubkey::find_program_address(
        &[b"withdraw_active", request.owner.as_ref()],
        program_id,
    );
    require_keys_eq!(user_active_info.key(), expected_active, ErrorCode::InvalidVaultValue);

    if user_active_info.lamports() == 0 {
        return Ok(());
    }

    let active = UserActiveWithdraw::try_deserialize(&mut user_active_info.data.borrow().as_ref())?;
    require!(active.request_id == request.id, ErrorCode::NoActiveWithdrawRequest);
    require!(active.bump == expected_bump, ErrorCode::InvalidVaultValue);

    let dest_lamports = owner_wallet
        .lamports()
        .checked_add(user_active_info.lamports())
        .ok_or(ErrorCode::InvalidVaultValue)?;
    **owner_wallet.lamports.borrow_mut() = dest_lamports;
    **user_active_info.lamports.borrow_mut() = 0;
    user_active_info.assign(&system_program::ID);
    user_active_info.resize(0)?;

    Ok(())
}

pub fn process_withdrawals_handler<'info>(
    ctx: Context<'info, ProcessWithdrawals<'info>>,
    max_loops: u32,
) -> Result<()> {
    require!(max_loops > 0, ErrorCode::ZeroAmount);
    require!(!ctx.accounts.vault_state.paused, ErrorCode::Paused);

    vault_math::require_lp_nav_synced_in_current_slot(
        ctx.accounts.vault_state.last_pnl_sync_slot,
    )?;

    let vault_balance = ctx.accounts.vault_token.amount;
    let supply = ctx.accounts.lp_mint.supply;
    let pnl = ctx.accounts.vault_state.reported_unrealized_pnl;
    require!(supply > 0, ErrorCode::InvalidVaultValue);

    let token_program = ctx.accounts.token_program.to_account_info();
    let lp_mint = ctx.accounts.lp_mint.to_account_info();
    let lp_escrow = ctx.accounts.lp_escrow.to_account_info();
    let vault_token = ctx.accounts.vault_token.to_account_info();
    let vault_authority = ctx.accounts.vault_state.to_account_info();
    let vault_bump = ctx.accounts.vault_state.bump;
    let program_id = ctx.program_id;

    let vault_state = &mut ctx.accounts.vault_state;

    let mut loops = 0u32;
    let mut remaining_accounts = ctx.remaining_accounts.iter();
    let mut running_balance = vault_balance;
    let mut running_supply = supply;

    while loops < max_loops && vault_state.next_unfulfilled_withdraw_id < vault_state.next_withdraw_request_id
    {
        let request_info = match remaining_accounts.next() {
            Some(acc) => acc,
            None => break,
        };
        let owner_usdc_info = match remaining_accounts.next() {
            Some(acc) => acc,
            None => break,
        };
        let user_active_info = match remaining_accounts.next() {
            Some(acc) => acc,
            None => break,
        };
        let owner_wallet_info = match remaining_accounts.next() {
            Some(acc) => acc,
            None => break,
        };

        let mut request_data = request_info.try_borrow_mut_data()?;
        let mut request =
            WithdrawalRequest::try_deserialize(&mut request_data.as_ref())?;

        let expected_id = vault_state.next_unfulfilled_withdraw_id;
        require!(request.id == expected_id, ErrorCode::InvalidVaultValue);

        if request.completed || request.shares_remaining == 0 {
            close_user_active_withdraw(
                user_active_info,
                owner_wallet_info,
                &request,
                program_id,
            )?;
            vault_state.next_unfulfilled_withdraw_id = expected_id
                .checked_add(1)
                .ok_or(ErrorCode::InvalidVaultValue)?;
            loops += 1;
            continue;
        }

        let free_excluding_this = vault_math::available_for_trading(
            running_balance,
            vault_state.total_locked_capital,
            vault_state
                .pending_withdraw_capital
                .saturating_sub(request.usdc_reserved),
        )?;
        let free = free_excluding_this
            .checked_add(request.usdc_reserved)
            .ok_or(ErrorCode::InvalidVaultValue)?;

        if free == 0 {
            break;
        }

        let full_usdc = lp_nav::usdc_for_withdraw(
            request.shares_remaining,
            running_balance,
            running_supply,
            pnl,
        )?;
        let usdc_to_pay = full_usdc.min(free);
        if usdc_to_pay == 0 {
            break;
        }

        let shares_to_burn = lp_nav::shares_for_usdc_out(
            usdc_to_pay,
            running_balance,
            running_supply,
            pnl,
        )?;
        if shares_to_burn == 0 {
            break;
        }
        let shares_to_burn = shares_to_burn.min(request.shares_remaining);
        let usdc_to_pay = lp_nav::usdc_for_withdraw(
            shares_to_burn,
            running_balance,
            running_supply,
            pnl,
        )?;

        let seeds: &[&[u8]] = &[b"vault", &[vault_bump]];
        let signer = &[seeds];

        token::burn(
            CpiContext::new_with_signer(
                token_program.key(),
                Burn {
                    mint: lp_mint.clone(),
                    from: lp_escrow.clone(),
                    authority: vault_authority.clone(),
                },
                signer,
            ),
            shares_to_burn,
        )?;

        token::transfer(
            CpiContext::new_with_signer(
                token_program.key(),
                Transfer {
                    from: vault_token.clone(),
                    to: owner_usdc_info.clone(),
                    authority: vault_authority.clone(),
                },
                signer,
            ),
            usdc_to_pay,
        )?;

        request.shares_remaining = request
            .shares_remaining
            .checked_sub(shares_to_burn)
            .ok_or(ErrorCode::InvalidVaultValue)?;
        request.usdc_reserved = request.usdc_reserved.saturating_sub(usdc_to_pay);

        vault_state.pending_withdraw_shares = vault_state
            .pending_withdraw_shares
            .checked_sub(shares_to_burn)
            .ok_or(ErrorCode::InvalidVaultValue)?;
        vault_state.pending_withdraw_capital = vault_state
            .pending_withdraw_capital
            .saturating_sub(usdc_to_pay);

        let finished = request.shares_remaining == 0;
        if finished {
            request.completed = true;
            request.usdc_reserved = 0;
            close_user_active_withdraw(
                user_active_info,
                owner_wallet_info,
                &request,
                program_id,
            )?;
            vault_state.next_unfulfilled_withdraw_id = expected_id
                .checked_add(1)
                .ok_or(ErrorCode::InvalidVaultValue)?;
        }

        running_balance = running_balance.saturating_sub(usdc_to_pay);
        running_supply = running_supply.saturating_sub(shares_to_burn);

        let mut writer: &mut [u8] = &mut request_data[8..];
        request.serialize(&mut writer)?;

        loops += 1;
    }

    Ok(())
}
