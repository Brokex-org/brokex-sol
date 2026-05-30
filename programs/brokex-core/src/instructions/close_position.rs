use anchor_lang::prelude::*;
use anchor_spl::token::{Token, TokenAccount};
use brokex_vault::program::BrokexVault;
use brokex_vault::VaultState;

use crate::close_engine::{execute_close, CloseCpiAccounts, CloseReason};
use crate::constants::*;
use crate::error::CoreError;
use crate::oracle;
use crate::state::*;

/// Closes an open position (full or partial) by the trader.
#[derive(Accounts)]
#[instruction(asset_id: String, trade_id: u64)]
pub struct ClosePosition<'info> {
    #[account(mut)]
    pub trader: Signer<'info>,

    #[account(
        seeds = [CONFIG_SEED],
        bump,
        constraint = !config.is_paused @ CoreError::Paused
    )]
    pub config: Box<Account<'info, ProtocolConfig>>,

    #[account(
        mut,
        seeds = [ASSET_SEED, asset_id.as_bytes()],
        bump,
    )]
    pub asset: Box<Account<'info, Asset>>,

    #[account(
        mut,
        seeds = [POSITION_SEED, trade_id.to_le_bytes().as_ref()],
        bump = position.bump,
        has_one = trader @ CoreError::Unauthorized,
    )]
    pub position: Box<Account<'info, Position>>,

    /// CHECK: Validated in `oracle::get_validated_price`
    pub pyth_price_update: UncheckedAccount<'info>,

    #[account(
        mut,
        constraint = vault_token_account.key() == config.vault @ CoreError::Unauthorized,
        constraint = vault_token_account.mint == config.usdc_mint
    )]
    pub vault_token_account: Account<'info, TokenAccount>,

    #[account(
        mut,
        constraint = trader_token_account.owner == trader.key(),
        constraint = trader_token_account.mint == config.usdc_mint
    )]
    pub trader_token_account: Account<'info, TokenAccount>,

    #[account(
        mut,
        constraint = core_collateral_token.owner == settlement_authority.key(),
        constraint = core_collateral_token.mint == config.usdc_mint
    )]
    pub core_collateral_token: Account<'info, TokenAccount>,

    /// CHECK: PDA signer for vault CPI; must match `VaultState.core`.
    #[account(seeds = [SETTLEMENT_SEED], bump)]
    pub settlement_authority: UncheckedAccount<'info>,

    pub vault_program: Program<'info, BrokexVault>,

    #[account(
        mut,
        seeds = [b"vault"],
        bump,
        seeds::program = vault_program.key(),
        constraint = vault_state.key() == config.vault_state @ CoreError::Unauthorized,
        constraint = vault_state.token_vault == vault_token_account.key(),
        constraint = vault_state.core == settlement_authority.key(),
    )]
    pub vault_state: Box<Account<'info, VaultState>>,

    pub token_program: Program<'info, Token>,
}

pub fn close_position_handler(
    ctx: Context<ClosePosition>,
    asset_id: String,
    _trade_id: u64,
    collateral_to_close: u64,
) -> Result<()> {
    require!(
        ctx.accounts.position.asset_id == asset_id,
        CoreError::Unauthorized
    );

    let oracle_price = oracle::get_validated_price(
        &ctx.accounts.pyth_price_update,
        &ctx.accounts.asset.pyth_feed.to_bytes(),
        60,
        200,
    )?;

    let cpi = CloseCpiAccounts {
        vault_token_account: ctx.accounts.vault_token_account.to_account_info(),
        core_collateral_token: ctx.accounts.core_collateral_token.to_account_info(),
        trader_token_account: ctx.accounts.trader_token_account.to_account_info(),
        settlement_authority: ctx.accounts.settlement_authority.to_account_info(),
        vault_state: ctx.accounts.vault_state.to_account_info(),
        vault_program: ctx.accounts.vault_program.to_account_info(),
        token_program: ctx.accounts.token_program.to_account_info(),
        settlement_bump: ctx.bumps.settlement_authority,
    };

    execute_close(
        &mut ctx.accounts.asset,
        &mut ctx.accounts.position,
        oracle_price,
        collateral_to_close,
        CloseReason::Market,
        &cpi,
    )?;

    msg!(
        "Position closed: ID={}, collateral_closed={}",
        asset_id,
        collateral_to_close
    );

    Ok(())
}
