use crate::constants::SETTLEMENT_SEED;
use crate::error::CoreError;
use crate::logic::{
    calculate_liquidation_price, capital_delta_close_remove_side, execution_price_with_spread,
    funding_fee_amount, funding_index_for_direction, signed_pnl, sync_risk_from_oi,
    touch_asset_funding, trade_lp_locked_capital,
};
use crate::state::*;
use anchor_lang::prelude::*;
use anchor_spl::token::{self, Transfer};
use brokex_vault::cpi::{accounts::VaultSettle, settle};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    Market,
    StopLoss,
    TakeProfit,
    Liquidation,
}

pub struct CloseCpiAccounts<'info> {
    pub vault_token_account: AccountInfo<'info>,
    pub core_collateral_token: AccountInfo<'info>,
    pub trader_token_account: AccountInfo<'info>,
    pub settlement_authority: AccountInfo<'info>,
    pub vault_state: AccountInfo<'info>,
    pub vault_program: AccountInfo<'info>,
    pub token_program: AccountInfo<'info>,
    pub settlement_bump: u8,
}

/// Unified close path: oracle must be validated by the caller.
/// Works from `collateral_to_close` — full close is `collateral_to_close == position.collateral`.
pub fn execute_close<'info>(
    asset: &mut Account<'info, Asset>,
    position: &mut Position,
    oracle_price: u64,
    collateral_to_close: u64,
    close_reason: CloseReason,
    cpi: &CloseCpiAccounts<'info>,
) -> Result<()> {
    require!(
        position.state == PositionState::Open,
        CoreError::PositionNotOpen
    );

    let collateral = position.collateral;
    require!(collateral_to_close > 0, CoreError::InvalidMarginAmount);
    require!(
        collateral_to_close <= collateral,
        CoreError::InvalidMarginAmount
    );

    if close_reason != CloseReason::Market {
        require!(
            collateral_to_close == collateral,
            CoreError::InvalidMarginAmount
        );
    }

    let (pos_size, pos_entry, pos_dir, open_idx, pos_lp) = (
        position.size,
        position.entry_price,
        position.direction,
        position.open_funding_index,
        position.lp_locked_capital,
    );

    let (oi_snap_l, oi_snap_s, base_spread_fp, base_spread_bps) = {
        (
            asset.oi_long,
            asset.oi_short,
            asset.base_spread_fp,
            asset.base_spread_bps,
        )
    };

    let close_price = execution_price_with_spread(
        oracle_price,
        base_spread_fp,
        base_spread_bps,
        pos_dir,
        true,
        oi_snap_l,
        oi_snap_s,
    )?;

    let now = Clock::get()?.unix_timestamp;
    touch_asset_funding(asset, now)?;
    let cur_idx = funding_index_for_direction(asset, pos_dir);

    let c = collateral as u128;
    let amount = collateral_to_close as u128;

    let mut oi_remove = u64::try_from(
        (pos_size as u128)
            .checked_mul(amount)
            .ok_or(CoreError::Overflow)?
            .checked_div(c)
            .ok_or(CoreError::Overflow)?,
    )
    .map_err(|_| error!(CoreError::Overflow))?;

    let mut funding_fee = funding_fee_amount(oi_remove, open_idx, cur_idx)?.min(collateral);
    let mut collateral_after_funding = collateral.saturating_sub(funding_fee);

    if collateral_to_close == collateral_after_funding && oi_remove < pos_size {
        let fee_full = funding_fee_amount(pos_size, open_idx, cur_idx)?.min(collateral);
        let collateral_if_full = collateral.saturating_sub(fee_full);
        require!(
            collateral_to_close == collateral_if_full,
            CoreError::PartialCloseUndercollateralized
        );
        oi_remove = pos_size;
        funding_fee = funding_fee_amount(oi_remove, open_idx, cur_idx)?.min(collateral);
        collateral_after_funding = collateral.saturating_sub(funding_fee);
    }

    require!(oi_remove > 0, CoreError::TradeSizeTooSmall);
    require!(oi_remove <= pos_size, CoreError::InvariantViolation);
    require!(
        collateral_to_close <= collateral_after_funding,
        CoreError::InsufficientMarginAfterFunding
    );

    let size_new = pos_size.saturating_sub(oi_remove);
    let (lp_remove, lp_new) = if size_new == 0 {
        (pos_lp, 0u64)
    } else {
        let lp_remain = trade_lp_locked_capital(size_new, asset.profit_cap_fp)?;
        let rem = pos_lp
            .checked_sub(lp_remain)
            .ok_or(CoreError::InvariantViolation)?;
        (rem, lp_remain)
    };

    let bump = cpi.settlement_bump;
    let bump_seed = [bump];
    let signer_seeds: &[&[u8]] = &[SETTLEMENT_SEED, &bump_seed];
    let signers: &[&[&[u8]]] = &[signer_seeds];

    if funding_fee > 0 {
        let cpi_accounts = Transfer {
            from: cpi.core_collateral_token.clone(),
            to: cpi.vault_token_account.clone(),
            authority: cpi.settlement_authority.clone(),
        };
        let cpi_ctx = CpiContext::new_with_signer(cpi.token_program.key(), cpi_accounts, signers);
        token::transfer(cpi_ctx, funding_fee)?;
    }

    let pnl_total = signed_pnl(pos_size, pos_entry, close_price, pos_dir)?;
    let pnl_slice = if oi_remove == pos_size {
        pnl_total
    } else {
        pnl_total
            .checked_mul(collateral_to_close as i128)
            .ok_or(CoreError::Overflow)?
            .checked_div(collateral as i128)
            .ok_or(CoreError::Overflow)?
    };

    let (final_state, core_pay_trader, vault_pay_trader_profit, vault_collect_loss) =
        if close_reason == CloseReason::Liquidation {
            require!(size_new == 0, CoreError::InvalidMarginAmount);
            (
                PositionState::Liquidated,
                0u64,
                0u64,
                collateral_after_funding,
            )
        } else if pnl_slice >= 0 {
            let profit = u64::try_from(pnl_slice).map_err(|_| error!(CoreError::Overflow))?;
            let terminal = if size_new == 0 {
                PositionState::Closed
            } else {
                PositionState::Open
            };
            (terminal, collateral_to_close, profit, 0u64)
        } else {
            let loss = u64::try_from(-pnl_slice).map_err(|_| error!(CoreError::Overflow))?;
            let collected = std::cmp::min(loss, collateral_to_close);
            let rem = collateral_to_close.saturating_sub(collected);
            let terminal = if size_new == 0 {
                PositionState::Closed
            } else {
                PositionState::Open
            };
            (terminal, rem, 0u64, collected)
        };

    let (new_rl, new_rs, delta_unlocked) = capital_delta_close_remove_side(
        asset.lp_locked_long,
        asset.lp_locked_short,
        pos_dir == PositionDirection::Long,
        lp_remove,
        asset.alpha_min_fp,
        asset.alpha_scale,
    )?;

    if delta_unlocked > 0 {
        let cpi_accounts = brokex_vault::cpi::accounts::UpdateLockedCapital {
            caller: cpi.settlement_authority.clone(),
            vault_state: cpi.vault_state.clone(),
            vault_token: cpi.vault_token_account.clone(),
        };
        let cpi_ctx = CpiContext::new_with_signer(cpi.vault_program.key(), cpi_accounts, signers);
        brokex_vault::cpi::update_locked_capital(cpi_ctx, -(delta_unlocked as i64))?;
    }

    let priced_remove = (oi_remove as u128)
        .checked_mul(pos_entry as u128)
        .ok_or(CoreError::Overflow)?;

    if pos_dir == PositionDirection::Long {
        asset.oi_long = asset
            .oi_long
            .checked_sub(oi_remove)
            .ok_or(CoreError::InvariantViolation)?;
        asset.sum_priced_oi_long = asset
            .sum_priced_oi_long
            .checked_sub(priced_remove)
            .ok_or(CoreError::InvariantViolation)?;
    } else {
        asset.oi_short = asset
            .oi_short
            .checked_sub(oi_remove)
            .ok_or(CoreError::InvariantViolation)?;
        asset.sum_priced_oi_short = asset
            .sum_priced_oi_short
            .checked_sub(priced_remove)
            .ok_or(CoreError::InvariantViolation)?;
    }
    asset.lp_locked_long = new_rl;
    asset.lp_locked_short = new_rs;
    sync_risk_from_oi(asset);

    let collateral_new = collateral_after_funding.saturating_sub(collateral_to_close);

    require!(
        (size_new == 0 && collateral_new == 0) || (size_new > 0 && collateral_new > 0),
        CoreError::PartialCloseUndercollateralized
    );

    position.size = size_new;
    position.collateral = collateral_new;
    position.lp_locked_capital = lp_new;

    if size_new == 0 {
        require!(collateral_new == 0, CoreError::InvariantViolation);
        position.state = final_state;
        position.liquidation_price = 0;
        position.close_price = close_price;
        position.close_time = now;
    } else {
        position.state = PositionState::Open;
        position.liquidation_price = calculate_liquidation_price(
            position.entry_price,
            size_new,
            collateral_new,
            position.direction,
            asset.liquidation_threshold_bps,
        )?;
        if close_reason == CloseReason::Market {
            match position.direction {
                PositionDirection::Long => {
                    require!(
                        close_price > position.liquidation_price,
                        CoreError::PositionUnhealthyAfterMarginRemoval
                    );
                }
                PositionDirection::Short => {
                    require!(
                        close_price < position.liquidation_price,
                        CoreError::PositionUnhealthyAfterMarginRemoval
                    );
                }
            }
        }
    }

    if core_pay_trader > 0 {
        let cpi_accounts = Transfer {
            from: cpi.core_collateral_token.clone(),
            to: cpi.trader_token_account.clone(),
            authority: cpi.settlement_authority.clone(),
        };
        let cpi_ctx = CpiContext::new_with_signer(cpi.token_program.key(), cpi_accounts, signers);
        token::transfer(cpi_ctx, core_pay_trader)?;
    }

    if vault_pay_trader_profit > 0 || vault_collect_loss > 0 {
        let cpi_accounts = VaultSettle {
            caller: cpi.settlement_authority.clone(),
            vault_state: cpi.vault_state.clone(),
            vault_token: cpi.vault_token_account.clone(),
            core_collateral_token: cpi.core_collateral_token.clone(),
            trader_token: cpi.trader_token_account.clone(),
            token_program: cpi.token_program.clone(),
        };
        let cpi_ctx = CpiContext::new_with_signer(cpi.vault_program.key(), cpi_accounts, signers);
        settle(cpi_ctx, vault_pay_trader_profit, vault_collect_loss)?;
    }

    Ok(())
}
