//! Vault integration tests (LiteSVM).
//!
//! **Artifact:** needs `target/deploy/brokex_vault.so` from the repo root, e.g.
//! `yarn prep:program-keys && anchor build` (or `yarn test:rust:litesvm`).
//!
//! **Stale `.so` symptom:** if almost every test fails on the first `Initialize` with
//! `InvalidProgramId` / `token_program` and logs show `Left` = some PDA and `Right` =
//! `Tokenkeg...`, the binary was built before the on-chain `Initialize` account list
//! matched this repo (for example after adding `lp_mint`). Rebuild the program and
//! re-run these tests.
use anchor_lang::{
    prelude::Pubkey,
    solana_program::{instruction::AccountMeta, instruction::Instruction, system_program},
    InstructionData, ToAccountMetas,
};
use anchor_litesvm::{AnchorContext, AnchorLiteSVM, Signer};
use brokex_vault::{
    accounts as vault_accounts, instruction as vault_ix, state::VaultState,
};
use litesvm_utils::{AssertionHelpers, TestHelpers, TransactionResult};
#[path = "../../brokex-core/tests/common/mod.rs"]
mod program_elf;

fn program_bytes() -> &'static [u8] {
    program_elf::load_program_elf("brokex_vault")
}

fn program_id() -> Pubkey {
    brokex_vault::id()
}

fn vault_state_pda() -> (Pubkey, u8) {
    Pubkey::find_program_address(&[b"vault"], &program_id())
}

fn vault_token_ata(mint: Pubkey, vault_state: Pubkey) -> Pubkey {
    spl_associated_token_account::get_associated_token_address(&vault_state, &mint)
}

fn exec(ctx: &mut AnchorContext, ix: Instruction, signers: &[&anchor_litesvm::Keypair]) -> TransactionResult {
    ctx.execute_instruction(ix, signers)
        .expect("execute_instruction wrapper error")
}

fn exec_ok(
    ctx: &mut AnchorContext,
    ix: Instruction,
    signers: &[&anchor_litesvm::Keypair],
) {
    exec(ctx, ix, signers).assert_success();
}

fn exec_ok_instructions(
    ctx: &mut AnchorContext,
    instructions: Vec<Instruction>,
    signers: &[&anchor_litesvm::Keypair],
) {
    ctx.execute_instructions(instructions, signers)
        .expect("execute_instructions wrapper error")
        .assert_success();
}

fn exec_instructions(
    ctx: &mut AnchorContext,
    instructions: Vec<Instruction>,
    signers: &[&anchor_litesvm::Keypair],
) -> TransactionResult {
    ctx.execute_instructions(instructions, signers)
        .expect("execute_instructions wrapper error")
}

/// Anchor logs / error strings use variant names or `#[msg(...)]` text.
fn assert_anchor_err(result: &TransactionResult, code: &str) {
    result.assert_failure();
    let ok_log = result.logs().iter().any(|l| l.contains(code));
    let ok_msg = result
        .error()
        .map(|e| e.contains(code))
        .unwrap_or(false);
    assert!(
        ok_log || ok_msg,
        "expected '{}' in logs or error; err={:?}\nlogs:\n{}",
        code,
        result.error(),
        result.logs().join("\n")
    );
}

fn token_balance(ctx: &AnchorContext, account: &Pubkey) -> u64 {
    let data = ctx.svm.get_account(account).expect("token account").data;
    u64::from_le_bytes(data[64..72].try_into().expect("amount bytes"))
}

fn lp_mint_pda(vault_state: Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"lp_mint", vault_state.as_ref()], &program_id()).0
}

fn user_lp_ata(owner: Pubkey, lp_mint: Pubkey) -> Pubkey {
    spl_associated_token_account::get_associated_token_address(&owner, &lp_mint)
}

fn withdraw_request_pda(id: u64) -> Pubkey {
    Pubkey::find_program_address(&[b"withdraw", &id.to_le_bytes()], &program_id()).0
}

fn user_active_withdraw_pda(owner: Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[b"withdraw_active", owner.as_ref()], &program_id()).0
}

struct Fixture {
    ctx: AnchorContext,
    admin: anchor_litesvm::Keypair,
    core: anchor_litesvm::Keypair,
    _trader: anchor_litesvm::Keypair,
    attacker: anchor_litesvm::Keypair,
    mint: Pubkey,
    vault_state: Pubkey,
    vault_token: Pubkey,
    lp_mint: Pubkey,
    lp_escrow: Pubkey,
    admin_ata: Pubkey,
    trader_ata: Pubkey,
    core_collateral_ata: Pubkey,
}

impl Fixture {
    fn new_uninitialized() -> Self {
        let mut ctx = AnchorLiteSVM::build_with_program(program_id(), program_bytes());
        let admin = ctx
            .create_funded_account(10_000_000_000)
            .expect("admin");
        let core = ctx
            .create_funded_account(10_000_000_000)
            .expect("core");
        let trader = ctx
            .create_funded_account(10_000_000_000)
            .expect("trader");
        let attacker = ctx
            .create_funded_account(10_000_000_000)
            .expect("attacker");

        let mint_kp = ctx.svm.create_token_mint(&admin, 6).expect("mint");
        let mint = mint_kp.pubkey();
        let (vault_state, _) = vault_state_pda();
        let vault_token = vault_token_ata(mint, vault_state);
        let lp_mint = lp_mint_pda(vault_state);
        let lp_escrow = user_lp_ata(vault_state, lp_mint);

        let admin_ata = ctx
            .svm
            .create_associated_token_account(&mint, &admin)
            .expect("admin ata");
        ctx.svm
            .mint_to(&mint, &admin_ata, &admin, 100_000_000)
            .expect("mint admin");

        let trader_ata = ctx
            .svm
            .create_associated_token_account(&mint, &trader)
            .expect("trader ata");

        let core_collateral_ata = ctx
            .svm
            .create_associated_token_account(&mint, &core)
            .expect("core collateral ata");
        ctx.svm
            .mint_to(&mint, &core_collateral_ata, &admin, 50_000_000)
            .expect("mint core collateral");

        Self {
            ctx,
            admin,
            core,
            _trader: trader,
            attacker,
            mint,
            vault_state,
            vault_token,
            lp_mint,
            lp_escrow,
            admin_ata,
            trader_ata,
            core_collateral_ata,
        }
    }

    fn init_ix(&self) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::Initialize {}.data(),
            vault_accounts::Initialize {
                admin: self.admin.pubkey(),
                vault_state: self.vault_state,
                stable_mint: self.mint,
                core: self.core.pubkey(),
                vault_token: self.vault_token,
                lp_mint: self.lp_mint,
                lp_escrow: self.lp_escrow,
                token_program: spl_token::id(),
                associated_token_program: spl_associated_token_account::id(),
                system_program: system_program::ID,
            }
            .to_account_metas(None),
        )
    }

    fn initialize(&mut self) {
        let ix = self.init_ix();
        exec_ok(&mut self.ctx, ix, &[&self.admin]);
    }

    fn deposit_ix(&self, admin_token: Pubkey, amount: u64) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::Deposit { amount }.data(),
            vault_accounts::VaultDeposit {
                admin: self.admin.pubkey(),
                vault_state: self.vault_state,
                admin_token,
                vault_token: self.vault_token,
                token_program: spl_token::id(),
            }
            .to_account_metas(None),
        )
    }

    fn withdraw_ix(&self, admin_token: Pubkey, amount: u64) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::Withdraw { amount }.data(),
            vault_accounts::VaultWithdraw {
                admin: self.admin.pubkey(),
                vault_state: self.vault_state,
                admin_token,
                vault_token: self.vault_token,
                token_program: spl_token::id(),
            }
            .to_account_metas(None),
        )
    }

    fn settle_ix(&self, profit: u64, loss: u64, caller: &anchor_litesvm::Keypair) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::Settle { profit, loss }.data(),
            vault_accounts::VaultSettle {
                caller: caller.pubkey(),
                vault_state: self.vault_state,
                vault_token: self.vault_token,
                core_collateral_token: self.core_collateral_ata,
                trader_token: self.trader_ata,
                token_program: spl_token::id(),
            }
            .to_account_metas(None),
        )
    }

    fn set_paused_ix(&self, paused: bool) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::SetPaused { paused }.data(),
            vault_accounts::AdminSetPaused {
                admin: self.admin.pubkey(),
                vault_state: self.vault_state,
            }
            .to_account_metas(None),
        )
    }

    fn update_locked_ix(&self, delta: i64) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::UpdateLockedCapital { delta }.data(),
            vault_accounts::UpdateLockedCapital {
                caller: self.core.pubkey(),
                vault_state: self.vault_state,
                vault_token: self.vault_token,
            }
            .to_account_metas(None),
        )
    }

    fn admin_set_pnl_ix(&self, reported_unrealized_pnl: i128) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::AdminSetReportedUnrealizedPnl {
                reported_unrealized_pnl,
            }
            .data(),
            vault_accounts::AdminSetReportedUnrealizedPnl {
                admin: self.admin.pubkey(),
                vault_state: self.vault_state,
                vault_token: self.vault_token,
            }
            .to_account_metas(None),
        )
    }

    /// Core CPI path used after `sync_vault_unrealized_pnl`; satisfies §26 same-slot LP NAV gate.
    fn core_set_pnl_ix(&self, reported_unrealized_pnl: i128) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::CoreSetReportedUnrealizedPnl {
                reported_unrealized_pnl,
            }
            .data(),
            vault_accounts::CoreSetReportedUnrealizedPnl {
                caller: self.core.pubkey(),
                vault_state: self.vault_state,
                vault_token: self.vault_token,
            }
            .to_account_metas(None),
        )
    }

    fn lp_deposit_ix(
        &self,
        user: &anchor_litesvm::Keypair,
        user_usdc: Pubkey,
        amount: u64,
        min_shares: u64,
    ) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::LpDeposit { amount, min_shares }.data(),
            vault_accounts::LpDeposit {
                user: user.pubkey(),
                vault_state: self.vault_state,
                user_usdc,
                vault_token: self.vault_token,
                lp_mint: self.lp_mint,
                user_lp: user_lp_ata(user.pubkey(), self.lp_mint),
                token_program: spl_token::id(),
            }
            .to_account_metas(None),
        )
    }

    fn lp_withdraw_ix(
        &self,
        user: &anchor_litesvm::Keypair,
        user_usdc: Pubkey,
        shares: u64,
        min_usdc: u64,
    ) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::LpWithdraw { shares, min_usdc }.data(),
            vault_accounts::LpWithdraw {
                user: user.pubkey(),
                vault_state: self.vault_state,
                user_usdc,
                vault_token: self.vault_token,
                lp_mint: self.lp_mint,
                user_lp: user_lp_ata(user.pubkey(), self.lp_mint),
                token_program: spl_token::id(),
            }
            .to_account_metas(None),
        )
    }

    fn vault_state_account(&self) -> VaultState {
        self.ctx.get_account(&self.vault_state).expect("vault state")
    }

    /// Same transaction as production: `core_set_reported_unrealized_pnl` then LP ix (§26).
    fn exec_lp_deposit(
        &mut self,
        user: &anchor_litesvm::Keypair,
        user_usdc: Pubkey,
        amount: u64,
        min_shares: u64,
    ) {
        self.ctx.svm.expire_blockhash();
        let sync = self.core_set_pnl_ix(0);
        let lp = self.lp_deposit_ix(user, user_usdc, amount, min_shares);
        exec_ok_instructions(&mut self.ctx, vec![sync, lp], &[user, &self.core]);
    }

    fn exec_lp_withdraw(
        &mut self,
        user: &anchor_litesvm::Keypair,
        user_usdc: Pubkey,
        shares: u64,
        min_usdc: u64,
    ) {
        self.ctx.svm.expire_blockhash();
        let sync = self.core_set_pnl_ix(0);
        let lp = self.lp_withdraw_ix(user, user_usdc, shares, min_usdc);
        exec_ok_instructions(&mut self.ctx, vec![sync, lp], &[user, &self.core]);
    }

    fn exec_lp_deposit_expect_err(
        &mut self,
        user: &anchor_litesvm::Keypair,
        user_usdc: Pubkey,
        amount: u64,
        min_shares: u64,
        code: &str,
    ) {
        self.ctx.svm.expire_blockhash();
        let sync = self.core_set_pnl_ix(0);
        let lp = self.lp_deposit_ix(user, user_usdc, amount, min_shares);
        let r = exec_instructions(&mut self.ctx, vec![sync, lp], &[user, &self.core]);
        assert_anchor_err(&r, code);
    }

    fn exec_lp_withdraw_expect_err(
        &mut self,
        user: &anchor_litesvm::Keypair,
        user_usdc: Pubkey,
        shares: u64,
        min_usdc: u64,
        code: &str,
    ) {
        self.ctx.svm.expire_blockhash();
        let sync = self.core_set_pnl_ix(0);
        let lp = self.lp_withdraw_ix(user, user_usdc, shares, min_usdc);
        let r = exec_instructions(&mut self.ctx, vec![sync, lp], &[user, &self.core]);
        assert_anchor_err(&r, code);
    }

    fn request_withdraw_ix(
        &self,
        user: &anchor_litesvm::Keypair,
        shares: u64,
        request_id: u64,
    ) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::RequestWithdraw { shares }.data(),
            vault_accounts::RequestWithdraw {
                user: user.pubkey(),
                vault_state: self.vault_state,
                user_active_withdraw: user_active_withdraw_pda(user.pubkey()),
                withdraw_request: withdraw_request_pda(request_id),
                vault_token: self.vault_token,
                lp_mint: self.lp_mint,
                user_lp: user_lp_ata(user.pubkey(), self.lp_mint),
                lp_escrow: self.lp_escrow,
                token_program: spl_token::id(),
                system_program: system_program::ID,
            }
            .to_account_metas(None),
        )
    }

    fn cancel_withdraw_request_ix(
        &self,
        user: &anchor_litesvm::Keypair,
        request_id: u64,
    ) -> Instruction {
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::CancelWithdrawRequest {}.data(),
            vault_accounts::CancelWithdrawRequest {
                user: user.pubkey(),
                vault_state: self.vault_state,
                user_active_withdraw: user_active_withdraw_pda(user.pubkey()),
                withdraw_request: withdraw_request_pda(request_id),
                lp_escrow: self.lp_escrow,
                user_lp: user_lp_ata(user.pubkey(), self.lp_mint),
                token_program: spl_token::id(),
            }
            .to_account_metas(None),
        )
    }

    fn process_withdrawals_ix(
        &self,
        keeper: &anchor_litesvm::Keypair,
        request_id: u64,
        owner: Pubkey,
        owner_usdc: Pubkey,
        user_active: Pubkey,
        max_loops: u32,
    ) -> Instruction {
        let mut metas = vault_accounts::ProcessWithdrawals {
            keeper: keeper.pubkey(),
            vault_state: self.vault_state,
            vault_token: self.vault_token,
            lp_mint: self.lp_mint,
            lp_escrow: self.lp_escrow,
            token_program: spl_token::id(),
        }
        .to_account_metas(None);
        metas.push(AccountMeta::new(withdraw_request_pda(request_id), false));
        metas.push(AccountMeta::new(owner_usdc, false));
        metas.push(AccountMeta::new(user_active, false));
        metas.push(AccountMeta::new(owner, false));
        Instruction::new_with_bytes(
            program_id(),
            &vault_ix::ProcessWithdrawals { max_loops }.data(),
            metas,
        )
    }

    fn exec_request_withdraw(
        &mut self,
        user: &anchor_litesvm::Keypair,
        shares: u64,
    ) -> u64 {
        self.ctx.svm.expire_blockhash();
        let request_id = self.vault_state_account().next_withdraw_request_id;
        let sync = self.core_set_pnl_ix(0);
        let req = self.request_withdraw_ix(user, shares, request_id);
        exec_ok_instructions(&mut self.ctx, vec![sync, req], &[user, &self.core]);
        request_id
    }

    fn exec_process_withdrawals(
        &mut self,
        keeper: &anchor_litesvm::Keypair,
        request_id: u64,
        owner: Pubkey,
        owner_usdc: Pubkey,
        max_loops: u32,
    ) {
        self.ctx.svm.expire_blockhash();
        let sync = self.core_set_pnl_ix(0);
        let proc = self.process_withdrawals_ix(
            keeper,
            request_id,
            owner,
            owner_usdc,
            user_active_withdraw_pda(owner),
            max_loops,
        );
        exec_ok_instructions(&mut self.ctx, vec![sync, proc], &[keeper, &self.core]);
    }

    fn setup_lp_user(&mut self, fund_usdc: u64) -> (anchor_litesvm::Keypair, Pubkey) {
        let lp_user = self
            .ctx
            .create_funded_account(5_000_000_000)
            .expect("lp user");
        let lp_usdc = self
            .ctx
            .svm
            .create_associated_token_account(&self.mint, &lp_user)
            .expect("lp usdc ata");
        self.ctx
            .svm
            .mint_to(&self.mint, &lp_usdc, &self.admin, fund_usdc)
            .expect("fund lp user");
        self.ctx
            .svm
            .create_associated_token_account(&self.lp_mint, &lp_user)
            .expect("user lp ata");
        (lp_user, lp_usdc)
    }
}

// ─── Happy path ─────────────────────────────────────────────────────────────

#[test]
fn vault_initialize_deposit_withdraw_settle_pause_flow() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();

    let st = f.vault_state_account();
    assert_eq!(st.admin, f.admin.pubkey());
    assert_eq!(st.core, f.core.pubkey());
    assert_eq!(st.stable_mint, f.mint);
    assert_eq!(st.token_vault, f.vault_token);
    assert!(!st.paused);

    f.ctx.svm.assert_token_balance(&f.vault_token, 0);

    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    f.ctx.svm.assert_token_balance(&f.vault_token, 10_000_000);

    let ix = f.withdraw_ix(f.admin_ata, 3_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    f.ctx.svm.assert_token_balance(&f.vault_token, 7_000_000);

    let ix = f.settle_ix(2_000_000, 0, &f.core);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    f.ctx.svm.assert_token_balance(&f.vault_token, 5_000_000);
    f.ctx.svm.assert_token_balance(&f.trader_ata, 2_000_000);

    let ix = f.set_paused_ix(true);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.set_paused_ix(false);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
}

#[test]
fn settle_breakeven_no_transfers() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let v_before = f.ctx.svm.get_account(&f.vault_token).unwrap().data;
    let t_before = f.ctx.svm.get_account(&f.trader_ata).unwrap().data;

    let ix = f.settle_ix(0, 0, &f.core);
    exec_ok(&mut f.ctx, ix, &[&f.core]);

    assert_eq!(
        f.ctx.svm.get_account(&f.vault_token).unwrap().data,
        v_before
    );
    assert_eq!(
        f.ctx.svm.get_account(&f.trader_ata).unwrap().data,
        t_before
    );
}

// ─── Initialize ─────────────────────────────────────────────────────────────

#[test]
fn initialize_duplicate_fails() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.init_ix();
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    r.assert_failure();
}

// ─── Auth / constraints ─────────────────────────────────────────────────────

#[test]
fn deposit_non_admin_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::Deposit { amount: 1_000_000 }.data(),
        vault_accounts::VaultDeposit {
            admin: f.attacker.pubkey(),
            vault_state: f.vault_state,
            admin_token: f.admin_ata,
            vault_token: f.vault_token,
            token_program: spl_token::id(),
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&f.attacker]);
    assert_anchor_err(&r, "NotOwner");
}

#[test]
fn withdraw_non_admin_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::Withdraw { amount: 1_000_000 }.data(),
        vault_accounts::VaultWithdraw {
            admin: f.attacker.pubkey(),
            vault_state: f.vault_state,
            admin_token: f.admin_ata,
            vault_token: f.vault_token,
            token_program: spl_token::id(),
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&f.attacker]);
    assert_anchor_err(&r, "NotOwner");
}

#[test]
fn set_paused_non_admin_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::SetPaused { paused: true }.data(),
        vault_accounts::AdminSetPaused {
            admin: f.attacker.pubkey(),
            vault_state: f.vault_state,
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&f.attacker]);
    assert_anchor_err(&r, "NotOwner");
}

#[test]
fn deposit_wrong_mint_admin_token_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();

    let wrong_mint_kp = f
        .ctx
        .svm
        .create_token_mint(&f.admin, 6)
        .expect("wrong mint");
    let wrong_mint = wrong_mint_kp.pubkey();
    let wrong_ata = f
        .ctx
        .svm
        .create_associated_token_account(&wrong_mint, &f.admin)
        .expect("wrong ata");
    f.ctx
        .svm
        .mint_to(&wrong_mint, &wrong_ata, &f.admin, 1_000_000)
        .expect("mint wrong");

    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::Deposit { amount: 1_000_000 }.data(),
        vault_accounts::VaultDeposit {
            admin: f.admin.pubkey(),
            vault_state: f.vault_state,
            admin_token: wrong_ata,
            vault_token: f.vault_token,
            token_program: spl_token::id(),
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "InvalidVaultValue");
}

#[test]
fn withdraw_wrong_mint_admin_token_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix_dep = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix_dep, &[&f.admin]);

    let wrong_mint_kp = f
        .ctx
        .svm
        .create_token_mint(&f.admin, 6)
        .expect("wrong mint");
    let wrong_mint = wrong_mint_kp.pubkey();
    let wrong_ata = f
        .ctx
        .svm
        .create_associated_token_account(&wrong_mint, &f.admin)
        .expect("wrong ata");
    f.ctx
        .svm
        .mint_to(&wrong_mint, &wrong_ata, &f.admin, 1_000_000)
        .expect("mint wrong");

    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::Withdraw { amount: 1_000_000 }.data(),
        vault_accounts::VaultWithdraw {
            admin: f.admin.pubkey(),
            vault_state: f.vault_state,
            admin_token: wrong_ata,
            vault_token: f.vault_token,
            token_program: spl_token::id(),
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "InvalidVaultValue");
}

// ─── Amounts ────────────────────────────────────────────────────────────────

#[test]
fn deposit_zero_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 0);
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "ZeroAmount");
}

#[test]
fn withdraw_zero_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.withdraw_ix(f.admin_ata, 0);
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "ZeroAmount");
}

#[test]
fn withdraw_exceeds_vault_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.withdraw_ix(f.admin_ata, 10_000_001);
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "InsufficientBalance");
}

// ─── Settle ──────────────────────────────────────────────────────────────────

#[test]
fn settle_non_core_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.settle_ix(1_000_000, 0, &f.attacker);
    let r = exec(&mut f.ctx, ix, &[&f.attacker]);
    assert_anchor_err(&r, "NotCore");
}

#[test]
fn settle_profit_exceeds_vault_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 5_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.settle_ix(6_000_000, 0, &f.core);
    let r = exec(&mut f.ctx, ix, &[&f.core]);
    assert_anchor_err(&r, "InsufficientFreeCapital");
}

#[test]
fn settle_profit_exceeds_free_capital_when_locked_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.update_locked_ix(9_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    // free capital 1M; profit 2M would dip into notionally locked USDC
    let ix = f.settle_ix(2_000_000, 0, &f.core);
    let r = exec(&mut f.ctx, ix, &[&f.core]);
    assert_anchor_err(&r, "InsufficientFreeCapital");
}

#[test]
fn settle_loss_is_collected_from_core_collateral() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);

    // Loss is transferred from core collateral to vault.
    let ix = f.settle_ix(0, 5_000_000, &f.core);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    f.ctx.svm.assert_token_balance(&f.vault_token, 15_000_000);
    f.ctx
        .svm
        .assert_token_balance(&f.core_collateral_ata, 45_000_000);
}

#[test]
fn settle_profit_and_loss_same_ix_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.settle_ix(1_000_000, 1_000_000, &f.core);
    let r = exec(&mut f.ctx, ix, &[&f.core]);
    assert_anchor_err(&r, "InvalidVaultValue");
}

// ─── Paused ─────────────────────────────────────────────────────────────────

#[test]
fn paused_blocks_deposit() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.set_paused_ix(true);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.deposit_ix(f.admin_ata, 1_000_000);
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "Paused");
}

#[test]
fn paused_blocks_withdraw() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.set_paused_ix(true);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.withdraw_ix(f.admin_ata, 1_000_000);
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "Paused");
}

#[test]
fn paused_blocks_settle() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.set_paused_ix(true);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.settle_ix(0, 0, &f.core);
    let r = exec(&mut f.ctx, ix, &[&f.core]);
    assert_anchor_err(&r, "Paused");
}

#[test]
fn unpause_restores_deposit() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.set_paused_ix(true);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.set_paused_ix(false);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.deposit_ix(f.admin_ata, 1_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
}

// ─── Public LP  ───────────────────────────────────────

#[test]
fn initialize_sets_lp_mint_and_withdraw_queue_defaults() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let st = f.vault_state_account();
    assert_eq!(st.lp_mint, f.lp_mint);
    assert_eq!(st.lp_escrow, f.lp_escrow);
    assert_eq!(st.reported_unrealized_pnl, 0);
    assert_eq!(st.total_locked_capital, 0);
    assert_eq!(st.last_pnl_sync_slot, u64::MAX);
    assert_eq!(st.next_withdraw_request_id, 1);
    assert_eq!(st.next_unfulfilled_withdraw_id, 1);
    assert_eq!(st.pending_withdraw_shares, 0);
    assert_eq!(st.pending_withdraw_capital, 0);
}

#[test]
fn lp_first_deposit_mints_one_share_per_raw_unit() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let lp_user = f
        .ctx
        .create_funded_account(5_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 10_000_000)
        .expect("fund lp user");
    f.ctx
        .svm
        .create_associated_token_account(&f.lp_mint, &lp_user)
        .expect("user lp ata");

    f.exec_lp_deposit(&lp_user, lp_usdc, 3_000_000, 0);

    f.ctx.svm.assert_token_balance(&f.vault_token, 3_000_000);
    let lp_ata = user_lp_ata(lp_user.pubkey(), f.lp_mint);
    f.ctx.svm.assert_token_balance(&lp_ata, 3_000_000);
}

#[test]
fn lp_deposit_rejects_without_same_slot_nav_sync() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let lp_user = f
        .ctx
        .create_funded_account(5_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 5_000_000)
        .expect("fund lp user");
    f.ctx
        .svm
        .create_associated_token_account(&f.lp_mint, &lp_user)
        .expect("user lp ata");

    let ix = f.lp_deposit_ix(&lp_user, lp_usdc, 1_000_000, 0);
    let r = exec(&mut f.ctx, ix, &[&lp_user]);
    assert_anchor_err(&r, "StaleLpNav");
}

#[test]
fn lp_second_deposit_mints_pro_rata_shares() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let lp_user = f
        .ctx
        .create_funded_account(5_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 50_000_000)
        .expect("fund lp user");
    f.ctx
        .svm
        .create_associated_token_account(&f.lp_mint, &lp_user)
        .expect("user lp ata");

    f.exec_lp_deposit(&lp_user, lp_usdc, 10_000_000, 0);
    // vault 10M, supply 10M LP; second deposit 10M USDC -> balance 20M, shares = 10M * 10M / 20M = 5M
    f.exec_lp_deposit(&lp_user, lp_usdc, 10_000_000, 0);
    let lp_ata = user_lp_ata(lp_user.pubkey(), f.lp_mint);
    f.ctx.svm.assert_token_balance(&lp_ata, 15_000_000);
    f.ctx.svm.assert_token_balance(&f.vault_token, 20_000_000);
}

#[test]
fn lp_deposit_rounds_to_zero_shares_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let lp_user = f
        .ctx
        .create_funded_account(5_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 20_000_000)
        .expect("fund lp user");
    f.ctx
        .svm
        .create_associated_token_account(&f.lp_mint, &lp_user)
        .expect("user lp ata");

    f.exec_lp_deposit(&lp_user, lp_usdc, 10_000_000, 0);

    f.ctx.svm.assert_token_balance(&f.vault_token, 10_000_000);
    f.exec_lp_deposit_expect_err(&lp_user, lp_usdc, 1, 0, "AmountTooSmall");
    f.ctx.svm.assert_token_balance(&f.vault_token, 10_000_000);
}

#[test]
fn lp_withdraw_instant_path_disabled() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(20_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 8_000_000, 0);
    f.exec_lp_withdraw_expect_err(&lp_user, lp_usdc, 2_000_000, 0, "InstantWithdrawDisabled");
}

#[test]
fn request_withdraw_escrows_shares_and_reserves_capital() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(20_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 8_000_000, 0);

    let shares = 3_000_000u64;
    let lp_ata = user_lp_ata(lp_user.pubkey(), f.lp_mint);
    let request_id = f.exec_request_withdraw(&lp_user, shares);

    f.ctx.svm.assert_token_balance(&lp_ata, 5_000_000);
    f.ctx.svm.assert_token_balance(&f.lp_escrow, shares);

    let st = f.vault_state_account();
    assert_eq!(st.pending_withdraw_shares, shares);
    assert!(st.pending_withdraw_capital > 0);
    assert_eq!(st.next_withdraw_request_id, request_id + 1);
    assert_eq!(st.next_unfulfilled_withdraw_id, request_id);
}

#[test]
fn lp_withdraw_rejects_instant_path_even_when_free_capital_tight() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(30_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 10_000_000, 0);
    let ix = f.update_locked_ix(9_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    f.exec_lp_withdraw_expect_err(&lp_user, lp_usdc, 9_000_000, 0, "InstantWithdrawDisabled");
}

#[test]
fn lp_deposit_zero_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let lp_user = f
        .ctx
        .create_funded_account(2_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 1_000_000)
        .expect("fund");
    f.ctx
        .svm
        .create_associated_token_account(&f.lp_mint, &lp_user)
        .expect("user lp ata");
    let ix = f.lp_deposit_ix(&lp_user, lp_usdc, 0, 0);
    let r = exec(&mut f.ctx, ix, &[&lp_user]);
    assert_anchor_err(&r, "ZeroAmount");
}

#[test]
fn request_withdraw_zero_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(5_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 1_000_000, 0);
    let request_id = f.vault_state_account().next_withdraw_request_id;
    let sync = f.core_set_pnl_ix(0);
    let req = f.request_withdraw_ix(&lp_user, 0, request_id);
    let r = exec_instructions(&mut f.ctx, vec![sync, req], &[&lp_user, &f.core]);
    assert_anchor_err(&r, "ZeroAmount");
}

#[test]
fn lp_deposit_slippage_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let lp_user = f
        .ctx
        .create_funded_account(2_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 5_000_000)
        .expect("fund");
    f.ctx
        .svm
        .create_associated_token_account(&f.lp_mint, &lp_user)
        .expect("user lp ata");
    // genesis mints 1:1; impossible min
    f.exec_lp_deposit_expect_err(&lp_user, lp_usdc, 1_000_000, 2_000_000, "SlippageExceeded");
}

#[test]
fn lp_withdraw_slippage_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(5_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 4_000_000, 0);
    f.exec_lp_withdraw_expect_err(&lp_user, lp_usdc, 1_000_000, 5_000_000, "InstantWithdrawDisabled");
}

#[test]
fn lp_deposit_paused_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.set_paused_ix(true);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let lp_user = f
        .ctx
        .create_funded_account(2_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 2_000_000)
        .expect("fund");
    f.ctx
        .svm
        .create_associated_token_account(&f.lp_mint, &lp_user)
        .expect("user lp ata");
    let ix = f.lp_deposit_ix(&lp_user, lp_usdc, 1_000_000, 0);
    let r = exec(&mut f.ctx, ix, &[&lp_user]);
    assert_anchor_err(&r, "Paused");
}

#[test]
fn request_withdraw_paused_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(5_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 2_000_000, 0);
    let ix = f.set_paused_ix(true);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let request_id = f.vault_state_account().next_withdraw_request_id;
    let sync = f.core_set_pnl_ix(0);
    let req = f.request_withdraw_ix(&lp_user, 500_000, request_id);
    let r = exec_instructions(&mut f.ctx, vec![sync, req], &[&lp_user, &f.core]);
    assert_anchor_err(&r, "Paused");
}

#[test]
fn admin_set_reported_pnl_non_admin_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::AdminSetReportedUnrealizedPnl {
            reported_unrealized_pnl: -1_000_000,
        }
        .data(),
        vault_accounts::AdminSetReportedUnrealizedPnl {
            admin: f.attacker.pubkey(),
            vault_state: f.vault_state,
            vault_token: f.vault_token,
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&f.attacker]);
    assert_anchor_err(&r, "NotOwner");
}

#[test]
fn admin_set_reported_pnl_updates_state() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 2_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.admin_set_pnl_ix(-500_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let st = f.vault_state_account();
    assert_eq!(st.reported_unrealized_pnl, -500_000);
}

#[test]
fn admin_set_reported_pnl_clamps_to_vault_balance() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 1_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.admin_set_pnl_ix(-9_999_999_999);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let st = f.vault_state_account();
    assert_eq!(st.reported_unrealized_pnl, -1_000_000);
}

#[test]
fn lp_deposit_rejects_wrong_lp_mint_pubkey() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let lp_user = f
        .ctx
        .create_funded_account(2_000_000_000)
        .expect("lp user");
    let lp_usdc = f
        .ctx
        .svm
        .create_associated_token_account(&f.mint, &lp_user)
        .expect("lp usdc ata");
    f.ctx
        .svm
        .mint_to(&f.mint, &lp_usdc, &f.admin, 2_000_000)
        .expect("fund");
    let wrong_mint_kp = f
        .ctx
        .svm
        .create_token_mint(&f.admin, 6)
        .expect("wrong mint");
    let wrong_mint = wrong_mint_kp.pubkey();
    f.ctx
        .svm
        .create_associated_token_account(&wrong_mint, &lp_user)
        .expect("wrong lp ata");
    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::LpDeposit {
            amount: 1_000_000,
            min_shares: 0,
        }
        .data(),
        vault_accounts::LpDeposit {
            user: lp_user.pubkey(),
            vault_state: f.vault_state,
            user_usdc: lp_usdc,
            vault_token: f.vault_token,
            lp_mint: wrong_mint,
            user_lp: user_lp_ata(lp_user.pubkey(), wrong_mint),
            token_program: spl_token::id(),
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&lp_user]);
    assert_anchor_err(&r, "InvalidVaultValue");
}

#[test]
fn update_locked_capital_non_core_rejected() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = Instruction::new_with_bytes(
        program_id(),
        &vault_ix::UpdateLockedCapital { delta: 1 }.data(),
        vault_accounts::UpdateLockedCapital {
            caller: f.attacker.pubkey(),
            vault_state: f.vault_state,
            vault_token: f.vault_token,
        }
        .to_account_metas(None),
    );
    let r = exec(&mut f.ctx, ix, &[&f.attacker]);
    assert_anchor_err(&r, "NotCore");
}

#[test]
fn update_locked_capital_core_succeeds() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 1_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.update_locked_ix(123);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    assert_eq!(f.vault_state_account().total_locked_capital, 123);
    let ix = f.update_locked_ix(-23);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    assert_eq!(f.vault_state_account().total_locked_capital, 100);
}

#[test]
fn admin_withdraw_rejects_when_amount_exceeds_free_capital() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.update_locked_ix(9_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    // free capital 1M; withdraw 2M
    let ix = f.withdraw_ix(f.admin_ata, 2_000_000);
    let r = exec(&mut f.ctx, ix, &[&f.admin]);
    assert_anchor_err(&r, "InsufficientFreeCapital");
}

#[test]
fn admin_withdraw_free_capital_succeeds() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 10_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.update_locked_ix(9_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.core]);
    let ix = f.withdraw_ix(f.admin_ata, 1_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    f.ctx.svm.assert_token_balance(&f.vault_token, 9_000_000);
}

#[test]
fn update_locked_capital_rejects_when_lock_exceeds_vault_balance() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let ix = f.deposit_ix(f.admin_ata, 5_000_000);
    exec_ok(&mut f.ctx, ix, &[&f.admin]);
    let ix = f.update_locked_ix(6_000_000);
    let r = exec(&mut f.ctx, ix, &[&f.core]);
    assert_anchor_err(&r, "InvalidVaultValue");
}

// ─── Queued LP withdrawals ────────────────────────────────────────────────────

#[test]
fn cancel_withdraw_request_returns_escrowed_shares() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(20_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 8_000_000, 0);
    let shares = 2_000_000u64;
    let request_id = f.exec_request_withdraw(&lp_user, shares);
    let lp_ata = user_lp_ata(lp_user.pubkey(), f.lp_mint);

    f.ctx.svm.expire_blockhash();
    let ix = f.cancel_withdraw_request_ix(&lp_user, request_id);
    exec_ok(&mut f.ctx, ix, &[&lp_user]);

    f.ctx.svm.assert_token_balance(&lp_ata, 8_000_000);
    f.ctx.svm.assert_token_balance(&f.lp_escrow, 0);
    let st = f.vault_state_account();
    assert_eq!(st.pending_withdraw_shares, 0);
    assert_eq!(st.pending_withdraw_capital, 0);
    assert_eq!(st.next_unfulfilled_withdraw_id, request_id + 1);
}

#[test]
fn process_withdrawals_pays_user_and_clears_request() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(20_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 8_000_000, 0);
    let shares = 2_000_000u64;
    let request_id = f.exec_request_withdraw(&lp_user, shares);

    let usdc_before = token_balance(&f.ctx, &lp_usdc);
    let keeper = f
        .ctx
        .create_funded_account(1_000_000_000)
        .expect("keeper");
    f.exec_process_withdrawals(&keeper, request_id, lp_user.pubkey(), lp_usdc, 1);

    let usdc_after = token_balance(&f.ctx, &lp_usdc);
    assert!(usdc_after > usdc_before);
    f.ctx.svm.assert_token_balance(&f.lp_escrow, 0);

    let st = f.vault_state_account();
    assert_eq!(st.pending_withdraw_shares, 0);
    assert_eq!(st.pending_withdraw_capital, 0);
    assert_eq!(st.next_unfulfilled_withdraw_id, request_id + 1);
    assert!(f
        .ctx
        .svm
        .get_account(&user_active_withdraw_pda(lp_user.pubkey()))
        .is_none());
}

#[test]
fn process_withdrawals_closes_user_active_and_allows_new_request() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_user, lp_usdc) = f.setup_lp_user(20_000_000);
    f.exec_lp_deposit(&lp_user, lp_usdc, 8_000_000, 0);
    let shares = 1_000_000u64;
    let request_id = f.exec_request_withdraw(&lp_user, shares);
    let keeper = f
        .ctx
        .create_funded_account(1_000_000_000)
        .expect("keeper");
    f.exec_process_withdrawals(&keeper, request_id, lp_user.pubkey(), lp_usdc, 1);
    assert!(f
        .ctx
        .svm
        .get_account(&user_active_withdraw_pda(lp_user.pubkey()))
        .is_none());
    let request_id_2 = f.exec_request_withdraw(&lp_user, shares);
    assert_eq!(request_id_2, request_id + 1);
}

#[test]
fn process_withdrawals_max_loops_limits_fifo_progress() {
    let mut f = Fixture::new_uninitialized();
    f.initialize();
    let (lp_a, usdc_a) = f.setup_lp_user(15_000_000);
    let (lp_b, usdc_b) = f.setup_lp_user(15_000_000);
    f.exec_lp_deposit(&lp_a, usdc_a, 5_000_000, 0);
    f.exec_lp_deposit(&lp_b, usdc_b, 5_000_000, 0);

    let shares = 1_000_000u64;
    let req_a = f.exec_request_withdraw(&lp_a, shares);
    let req_b = f.exec_request_withdraw(&lp_b, shares);

    let keeper = f
        .ctx
        .create_funded_account(1_000_000_000)
        .expect("keeper");
    f.ctx.svm.expire_blockhash();
    let sync = f.core_set_pnl_ix(0);
    let proc = f.process_withdrawals_ix(
        &keeper,
        req_a,
        lp_a.pubkey(),
        usdc_a,
        user_active_withdraw_pda(lp_a.pubkey()),
        1,
    );
    // Pass second request accounts too; max_loops=1 should only fulfill the first FIFO entry.
    let mut metas = proc.accounts.clone();
    metas.push(AccountMeta::new(withdraw_request_pda(req_b), false));
    metas.push(AccountMeta::new(usdc_b, false));
    metas.push(AccountMeta::new(
        user_active_withdraw_pda(lp_b.pubkey()),
        false,
    ));
    metas.push(AccountMeta::new(lp_b.pubkey(), false));
    let proc = Instruction::new_with_bytes(program_id(), &proc.data, metas);
    exec_ok_instructions(&mut f.ctx, vec![sync, proc], &[&keeper, &f.core]);

    let st = f.vault_state_account();
    assert_eq!(st.next_unfulfilled_withdraw_id, req_a + 1);
    assert_eq!(st.pending_withdraw_shares, shares);
    assert!(st.pending_withdraw_capital > 0);
    f.ctx.svm.assert_token_balance(&f.lp_escrow, shares);
}
