/**
 * Integration tests for `brokex-vault` (localnet via `anchor test`).
 *
 * Prerequisites: `anchor build`, then `anchor test` (deploys programs + runs this file).
 * Prefer `anchor test --validator legacy` if the default Surfpool validator misbehaves.
 *
 * Provider wallet is `Anchor.toml` `[provider].wallet` (repo `keys/localnet-authority.json`).
 */
import * as anchor from "@coral-xyz/anchor";
import { Program, BN, AnchorError } from "@coral-xyz/anchor";
import { expect } from "chai";
import {
  Keypair,
  LAMPORTS_PER_SOL,
  PublicKey,
  SystemProgram,
  TransactionInstruction,
} from "@solana/web3.js";
import {
  TOKEN_PROGRAM_ID,
  ASSOCIATED_TOKEN_PROGRAM_ID,
  createMint,
  getAccount,
  getAssociatedTokenAddressSync,
  mintTo,
  getOrCreateAssociatedTokenAccount,
} from "@solana/spl-token";
import type { BrokexVault } from "../target/types/brokex_vault";

// Use `require` so the IDL matches Node’s JSON shape under ts-mocha (ESM `import` can wrap `default`
// and drop `address`, which breaks PDAs and yields InstructionFallbackNotFound). Equivalent:
// `import idl from "../target/idl/brokex_vault.json"` once your runner resolves JSON like Node.
// eslint-disable-next-line @typescript-eslint/no-require-imports
const idl = require("../target/idl/brokex_vault.json") as BrokexVault;

function expectAnchorCode(err: unknown, code: string) {
  expect(err).to.be.instanceOf(AnchorError);
  const e = err as AnchorError;
  expect(e.error?.errorCode?.code).to.equal(code);
}

describe("brokex_vault", () => {
  const provider = anchor.AnchorProvider.env();
  anchor.setProvider(provider);

  // Second arg is `provider`; program id comes from `idl.address`.
  const program = new Program(idl, provider) as Program<BrokexVault>;

  const admin = (provider.wallet as anchor.Wallet).payer;
  const core = Keypair.generate();
  const trader = Keypair.generate();
  const attacker = Keypair.generate();

  let mint: PublicKey;
  let vaultStatePda: PublicKey;
  let vaultTokenAta: PublicKey;
  let adminAta: PublicKey;
  let traderAta: PublicKey;
  let coreCollateralAta: PublicKey;
  let sharedWithLifecycle = false;
  let vaultCoreAuthority: PublicKey;

  const ONE = new BN(1_000_000); // 1.0 token @ 6 decimals
  const TEN = new BN(10_000_000);
  /** Raw token amount at 6 decimals (spl-token `mintTo`). */
  const RAW_100 = BigInt(100_000_000);
  const RAW_50 = BigInt(50_000_000);

  before(async () => {
    const conn = provider.connection;

    for (const kp of [admin, core, trader, attacker]) {
      const sig = await conn.requestAirdrop(kp.publicKey, 5 * LAMPORTS_PER_SOL);
      await conn.confirmTransaction(sig, "confirmed");
    }

    vaultStatePda = PublicKey.findProgramAddressSync(
      [Buffer.from("vault")],
      program.programId
    )[0];

    const existingVault = await conn.getAccountInfo(vaultStatePda);
    sharedWithLifecycle = existingVault !== null;

    if (!sharedWithLifecycle) {
      mint = await createMint(
        conn,
        admin,
        admin.publicKey,
        null,
        6,
        undefined,
        undefined,
        TOKEN_PROGRAM_ID
      );

      vaultTokenAta = getAssociatedTokenAddressSync(
        mint,
        vaultStatePda,
        true,
        TOKEN_PROGRAM_ID,
        ASSOCIATED_TOKEN_PROGRAM_ID
      );

      await program.methods
        .initialize()
        .accountsPartial({
          admin: admin.publicKey,
          stableMint: mint,
          core: core.publicKey,
          tokenProgram: TOKEN_PROGRAM_ID,
          associatedTokenProgram: ASSOCIATED_TOKEN_PROGRAM_ID,
          systemProgram: SystemProgram.programId,
        })
        .rpc();
      vaultCoreAuthority = core.publicKey;
    } else {
      const state = await program.account.vaultState.fetch(vaultStatePda);
      mint = state.stableMint;
      vaultCoreAuthority = state.core;
      vaultTokenAta = getAssociatedTokenAddressSync(
        mint,
        vaultStatePda,
        true,
        TOKEN_PROGRAM_ID,
        ASSOCIATED_TOKEN_PROGRAM_ID
      );
    }

    const adminAtaInfo = await getOrCreateAssociatedTokenAccount(
      conn,
      admin,
      mint,
      admin.publicKey
    );
    adminAta = adminAtaInfo.address;

    if (!sharedWithLifecycle) {
      await mintTo(conn, admin, mint, adminAta, admin.publicKey, RAW_100);
    }

    const traderInfo = await getOrCreateAssociatedTokenAccount(
      conn,
      admin,
      mint,
      trader.publicKey
    );
    traderAta = traderInfo.address;

    const coreColInfo = await getOrCreateAssociatedTokenAccount(
      conn,
      admin,
      mint,
      core.publicKey
    );
    coreCollateralAta = coreColInfo.address;
    if (!sharedWithLifecycle) {
      await mintTo(conn, admin, mint, coreCollateralAta, admin.publicKey, RAW_50);
    }
  });

  describe("standalone vault lifecycle", function () {
    before(function () {
      if (sharedWithLifecycle) {
        this.skip();
      }
    });

  it("initialize — vault state + vault ATA wired correctly", async () => {
    const state = await program.account.vaultState.fetch(vaultStatePda);
    expect(state.admin.equals(admin.publicKey)).to.be.true;
    expect(state.core.equals(core.publicKey)).to.be.true;
    expect(state.stableMint.equals(mint)).to.be.true;
    expect(state.tokenVault.equals(vaultTokenAta)).to.be.true;
    expect(state.paused).to.be.false;

    const vt = await getAccount(provider.connection, vaultTokenAta);
    expect(vt.amount).to.equal(BigInt(0));
    expect(vt.owner.equals(vaultStatePda)).to.be.true;
  });

  it("initialize — cannot run twice", async () => {
    let failed = false;
    try {
      await program.methods
        .initialize()
        .accountsPartial({
          admin: admin.publicKey,
          stableMint: mint,
          core: core.publicKey,
          tokenProgram: TOKEN_PROGRAM_ID,
          associatedTokenProgram: ASSOCIATED_TOKEN_PROGRAM_ID,
          systemProgram: SystemProgram.programId,
        })
        .rpc();
    } catch {
      failed = true;
    }
    expect(
      failed,
      "second initialize must fail (vault PDA already initialized)"
    ).to.be.true;
  });

  it("deposit — vault up, admin down", async () => {
    const beforeVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const beforeAdmin = (await getAccount(provider.connection, adminAta))
      .amount;

    await program.methods
      .deposit(TEN)
      .accountsPartial({
        admin: admin.publicKey,
        adminToken: adminAta,
        vaultToken: vaultTokenAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .rpc();

    const afterVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const afterAdmin = (await getAccount(provider.connection, adminAta)).amount;

    expect(afterVault - beforeVault).to.equal(BigInt(TEN.toString()));
    expect(beforeAdmin - afterAdmin).to.equal(BigInt(TEN.toString()));
  });

  it("withdraw — vault down, admin up (partial)", async () => {
    const withdrawAmt = new BN(3_000_000);
    const beforeVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const beforeAdmin = (await getAccount(provider.connection, adminAta))
      .amount;

    await program.methods
      .withdraw(withdrawAmt)
      .accountsPartial({
        admin: admin.publicKey,
        adminToken: adminAta,
        vaultToken: vaultTokenAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .rpc();

    const afterVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const afterAdmin = (await getAccount(provider.connection, adminAta)).amount;

    expect(beforeVault - afterVault).to.equal(BigInt(withdrawAmt.toString()));
    expect(afterAdmin - beforeAdmin).to.equal(BigInt(withdrawAmt.toString()));
  });

  it("settle — profit to trader", async () => {
    const profit = new BN(2_000_000);
    const beforeVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const beforeTrader = (await getAccount(provider.connection, traderAta))
      .amount;

    await program.methods
      .settle(profit, new BN(0))
      .accountsPartial({
        caller: core.publicKey,
        vaultState: vaultStatePda,
        vaultToken: vaultTokenAta,
        coreCollateralToken: coreCollateralAta,
        traderToken: traderAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .signers([core])
      .rpc();

    const afterVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const afterTrader = (await getAccount(provider.connection, traderAta))
      .amount;

    expect(beforeVault - afterVault).to.equal(BigInt(profit.toString()));
    expect(afterTrader - beforeTrader).to.equal(BigInt(profit.toString()));
  });

  it("settle — loss collected from core collateral", async () => {
    const loss = new BN(4_000_000);
    const beforeVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const beforeCoreCol = (
      await getAccount(provider.connection, coreCollateralAta)
    ).amount;

    await program.methods
      .settle(new BN(0), loss)
      .accountsPartial({
        caller: core.publicKey,
        vaultState: vaultStatePda,
        vaultToken: vaultTokenAta,
        coreCollateralToken: coreCollateralAta,
        traderToken: traderAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .signers([core])
      .rpc();

    const afterVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const afterCoreCol = (
      await getAccount(provider.connection, coreCollateralAta)
    ).amount;
    expect(afterVault - beforeVault).to.equal(BigInt(loss.toString()));
    expect(beforeCoreCol - afterCoreCol).to.equal(BigInt(loss.toString()));
  });

  it("settle — break-even (no transfers)", async () => {
    const beforeVault = (await getAccount(provider.connection, vaultTokenAta))
      .amount;
    const beforeTrader = (await getAccount(provider.connection, traderAta))
      .amount;
    await program.methods
      .settle(new BN(0), new BN(0))
      .accountsPartial({
        caller: core.publicKey,
        vaultState: vaultStatePda,
        vaultToken: vaultTokenAta,
        coreCollateralToken: coreCollateralAta,
        traderToken: traderAta,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .signers([core])
      .rpc();

    expect(
      (await getAccount(provider.connection, vaultTokenAta)).amount
    ).to.equal(beforeVault);
    expect((await getAccount(provider.connection, traderAta)).amount).to.equal(
      beforeTrader
    );
  });

  describe("constraint errors", () => {
    it("deposit — non-admin → NotOwner", async () => {
      const ata = await getOrCreateAssociatedTokenAccount(
        provider.connection,
        attacker,
        mint,
        attacker.publicKey
      );
      await mintTo(
        provider.connection,
        admin,
        mint,
        ata.address,
        admin.publicKey,
        BigInt(ONE.toString())
      );

      try {
        await program.methods
          .deposit(ONE)
          .accountsPartial({
            admin: attacker.publicKey,
            adminToken: ata.address,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([attacker])
          .rpc();
        expect.fail("expected NotOwner");
      } catch (e) {
        expectAnchorCode(e, "NotOwner");
      }
    });

    it("deposit — wrong mint on admin_token → InvalidVaultValue", async () => {
      const conn = provider.connection;
      const wrongMint = await createMint(
        conn,
        admin,
        admin.publicKey,
        null,
        6,
        undefined,
        undefined,
        TOKEN_PROGRAM_ID
      );
      const wrongAta = (
        await getOrCreateAssociatedTokenAccount(
          conn,
          admin,
          wrongMint,
          admin.publicKey
        )
      ).address;
      await mintTo(
        conn,
        admin,
        wrongMint,
        wrongAta,
        admin.publicKey,
        BigInt(10_000_000)
      );

      try {
        await program.methods
          .deposit(ONE)
          .accountsPartial({
            admin: admin.publicKey,
            adminToken: wrongAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .rpc();
        expect.fail("expected InvalidVaultValue");
      } catch (e) {
        expectAnchorCode(e, "InvalidVaultValue");
      }
    });

    it("withdraw — wrong mint on admin_token → InvalidVaultValue", async () => {
      const conn = provider.connection;
      const wrongMint = await createMint(
        conn,
        admin,
        admin.publicKey,
        null,
        6,
        undefined,
        undefined,
        TOKEN_PROGRAM_ID
      );
      const wrongAta = (
        await getOrCreateAssociatedTokenAccount(
          conn,
          admin,
          wrongMint,
          admin.publicKey
        )
      ).address;
      await mintTo(
        conn,
        admin,
        wrongMint,
        wrongAta,
        admin.publicKey,
        BigInt(10_000_000)
      );

      try {
        await program.methods
          .withdraw(ONE)
          .accountsPartial({
            admin: admin.publicKey,
            adminToken: wrongAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .rpc();
        expect.fail("expected InvalidVaultValue");
      } catch (e) {
        expectAnchorCode(e, "InvalidVaultValue");
      }
    });

    it("withdraw — non-admin → NotOwner", async () => {
      try {
        await program.methods
          .withdraw(ONE)
          .accountsPartial({
            admin: attacker.publicKey,
            adminToken: adminAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([attacker])
          .rpc();
        expect.fail("expected NotOwner");
      } catch (e) {
        expectAnchorCode(e, "NotOwner");
      }
    });

    it("withdraw — amount exceeds vault balance → InsufficientBalance", async () => {
      const vaultBal = (await getAccount(provider.connection, vaultTokenAta))
        .amount;
      const tooMuch = new BN(vaultBal.toString()).add(new BN(1));
      try {
        await program.methods
          .withdraw(tooMuch)
          .accountsPartial({
            admin: admin.publicKey,
            adminToken: adminAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .rpc();
        expect.fail("expected InsufficientBalance");
      } catch (e) {
        expectAnchorCode(e, "InsufficientBalance");
      }
    });

    it("deposit — zero amount → ZeroAmount", async () => {
      try {
        await program.methods
          .deposit(new BN(0))
          .accountsPartial({
            admin: admin.publicKey,
            adminToken: adminAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .rpc();
        expect.fail("expected ZeroAmount");
      } catch (e) {
        expectAnchorCode(e, "ZeroAmount");
      }
    });

    it("withdraw — zero amount → ZeroAmount", async () => {
      try {
        await program.methods
          .withdraw(new BN(0))
          .accountsPartial({
            admin: admin.publicKey,
            adminToken: adminAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .rpc();
        expect.fail("expected ZeroAmount");
      } catch (e) {
        expectAnchorCode(e, "ZeroAmount");
      }
    });

    it("settle — wrong caller → NotCore", async () => {
      try {
        await program.methods
          .settle(new BN(1), new BN(0))
          .accountsPartial({
            caller: trader.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
            coreCollateralToken: coreCollateralAta,
            traderToken: traderAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([trader])
          .rpc();
        expect.fail("expected NotCore");
      } catch (e) {
        expectAnchorCode(e, "NotCore");
      }
    });

    it("settle — profit exceeds vault balance → InsufficientBalance", async () => {
      const vaultBal = (await getAccount(provider.connection, vaultTokenAta))
        .amount;
      const tooMuch = new BN(vaultBal.toString()).add(new BN(1));
      try {
        await program.methods
          .settle(tooMuch, new BN(0))
          .accountsPartial({
            caller: core.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
            coreCollateralToken: coreCollateralAta,
            traderToken: traderAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([core])
          .rpc();
        expect.fail("expected InsufficientBalance");
      } catch (e) {
        expectAnchorCode(e, "InsufficientBalance");
      }
    });

    it("settle — profit and loss both non-zero → InvalidVaultValue", async () => {
      try {
        await program.methods
          .settle(new BN(1_000_000), new BN(1_000_000))
          .accountsPartial({
            caller: core.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
            coreCollateralToken: coreCollateralAta,
            traderToken: traderAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([core])
          .rpc();
        expect.fail("expected InvalidVaultValue");
      } catch (e) {
        expectAnchorCode(e, "InvalidVaultValue");
      }
    });

    it("paused — deposit / withdraw / settle reject with Paused", async () => {
      await program.methods
        .setPaused(true)
        .accountsPartial({
          admin: admin.publicKey,
        })
        .rpc();

      try {
        await program.methods
          .deposit(ONE)
          .accountsPartial({
            admin: admin.publicKey,
            adminToken: adminAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .rpc();
        expect.fail("expected Paused");
      } catch (e) {
        expectAnchorCode(e, "Paused");
      }

      try {
        await program.methods
          .withdraw(ONE)
          .accountsPartial({
            admin: admin.publicKey,
            adminToken: adminAta,
            vaultToken: vaultTokenAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .rpc();
        expect.fail("expected Paused");
      } catch (e) {
        expectAnchorCode(e, "Paused");
      }

      try {
        await program.methods
          .settle(new BN(0), new BN(0))
          .accountsPartial({
            caller: core.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
            coreCollateralToken: coreCollateralAta,
            traderToken: traderAta,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([core])
          .rpc();
        expect.fail("expected Paused");
      } catch (e) {
        expectAnchorCode(e, "Paused");
      }

      await program.methods
        .setPaused(false)
        .accountsPartial({
          admin: admin.publicKey,
        })
        .rpc();
    });
  });
  });

  describe("queued LP withdrawals", () => {
    const lpUser = Keypair.generate();
    let lpMint: PublicKey;
    let lpEscrow: PublicKey;
    let lpUserUsdc: PublicKey;
    let lpUserLp: PublicKey;
    let lpUserShareBalance: BN;

    function withdrawRequestPda(requestId: BN): PublicKey {
      return PublicKey.findProgramAddressSync(
        [Buffer.from("withdraw"), requestId.toArrayLike(Buffer, "le", 8)],
        program.programId
      )[0];
    }

    async function navSyncPreInstruction(): Promise<TransactionInstruction> {
      if (vaultCoreAuthority.equals(core.publicKey)) {
        return program.methods
          .coreSetReportedUnrealizedPnl(new BN(0))
          .accountsPartial({
            caller: core.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
          })
          .signers([core])
          .instruction();
      }
      return program.methods
        .adminSetReportedUnrealizedPnl(new BN(0))
        .accountsPartial({
          admin: admin.publicKey,
          vaultState: vaultStatePda,
          vaultToken: vaultTokenAta,
        })
        .instruction();
    }

    async function syncNavAndRun<T>(
      fn: (navSync: TransactionInstruction) => Promise<T>
    ): Promise<T> {
      const navSync = await navSyncPreInstruction();
      return fn(navSync);
    }

    before(async () => {
      const conn = provider.connection;
      const sig = await conn.requestAirdrop(lpUser.publicKey, 5 * LAMPORTS_PER_SOL);
      await conn.confirmTransaction(sig, "confirmed");

      const state = await program.account.vaultState.fetch(vaultStatePda);
      lpMint = state.lpMint;
      lpEscrow = state.lpEscrow;

      lpUserUsdc = (
        await getOrCreateAssociatedTokenAccount(conn, admin, mint, lpUser.publicKey)
      ).address;
      await mintTo(conn, admin, mint, lpUserUsdc, admin.publicKey, RAW_50);
      if (sharedWithLifecycle) {
        await mintTo(
          conn,
          admin,
          mint,
          lpUserUsdc,
          admin.publicKey,
          BigInt(3_000_000_000)
        );
      }

      lpUserLp = (
        await getOrCreateAssociatedTokenAccount(
          conn,
          admin,
          lpMint,
          lpUser.publicKey
        )
      ).address;

      const depositUsdc = sharedWithLifecycle
        ? new BN(2_000_000_000)
        : TEN;

      await syncNavAndRun((navSync) =>
        program.methods
          .lpDeposit(depositUsdc, new BN(0))
          .preInstructions([navSync])
          .accountsPartial({
            user: lpUser.publicKey,
            userUsdc: lpUserUsdc,
            vaultToken: vaultTokenAta,
            lpMint,
            userLp: lpUserLp,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([lpUser])
          .rpc()
      );

      lpUserShareBalance = new BN(
        (await getAccount(conn, lpUserLp)).amount.toString()
      );
      expect(lpUserShareBalance.gt(new BN(0))).to.be.true;
    });

    it("initialize — withdraw queue defaults on vault state", async () => {
      const state = await program.account.vaultState.fetch(vaultStatePda);
      if (!sharedWithLifecycle) {
        expect(state.nextWithdrawRequestId.toNumber()).to.equal(1);
        expect(state.nextUnfulfilledWithdrawId.toNumber()).to.equal(1);
        expect(state.pendingWithdrawShares.toNumber()).to.equal(0);
        expect(state.pendingWithdrawCapital.toNumber()).to.equal(0);
      }
      expect(state.lpEscrow.equals(lpEscrow)).to.be.true;
    });

    it("lpWithdraw — instant path disabled", async () => {
      try {
        await syncNavAndRun((navSync) =>
          program.methods
            .lpWithdraw(ONE, new BN(0))
            .preInstructions([navSync])
            .accountsPartial({
              user: lpUser.publicKey,
              userUsdc: lpUserUsdc,
              vaultToken: vaultTokenAta,
              lpMint,
              userLp: lpUserLp,
              tokenProgram: TOKEN_PROGRAM_ID,
            })
            .signers([lpUser])
            .rpc()
        );
        expect.fail("expected InstantWithdrawDisabled");
      } catch (e) {
        expectAnchorCode(e, "InstantWithdrawDisabled");
      }
    });

    it("requestWithdraw → processWithdrawals — pays USDC and clears reserve", async () => {
      const shares = lpUserShareBalance.div(new BN(4));
      expect(shares.gt(new BN(0))).to.be.true;
      const stateBefore = await program.account.vaultState.fetch(vaultStatePda);
      const requestId = stateBefore.nextWithdrawRequestId;

      await syncNavAndRun((navSync) =>
        program.methods
          .requestWithdraw(shares)
          .preInstructions([navSync])
          .accountsPartial({
            user: lpUser.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
            lpMint,
            userLp: lpUserLp,
            lpEscrow,
            tokenProgram: TOKEN_PROGRAM_ID,
            systemProgram: SystemProgram.programId,
          })
          .signers([lpUser])
          .rpc()
      );

      const mid = await program.account.vaultState.fetch(vaultStatePda);
      expect(mid.pendingWithdrawShares.toString()).to.equal(shares.toString());
      expect(mid.pendingWithdrawCapital.toNumber()).to.be.greaterThan(0);

      const usdcBefore = (await getAccount(provider.connection, lpUserUsdc)).amount;

      await syncNavAndRun((navSync) =>
        program.methods
          .processWithdrawals(1)
          .preInstructions([navSync])
          .accountsPartial({
            keeper: attacker.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
            lpMint,
            lpEscrow,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .remainingAccounts([
            {
              pubkey: PublicKey.findProgramAddressSync(
                [Buffer.from("withdraw"), requestId.toArrayLike(Buffer, "le", 8)],
                program.programId
              )[0],
              isWritable: true,
              isSigner: false,
            },
            { pubkey: lpUserUsdc, isWritable: true, isSigner: false },
            {
              pubkey: PublicKey.findProgramAddressSync(
                [Buffer.from("withdraw_active"), lpUser.publicKey.toBuffer()],
                program.programId
              )[0],
              isWritable: true,
              isSigner: false,
            },
            { pubkey: lpUser.publicKey, isWritable: true, isSigner: false },
          ])
          .signers([attacker])
          .rpc()
      );

      const usdcAfter = (await getAccount(provider.connection, lpUserUsdc)).amount;
      expect(usdcAfter > usdcBefore).to.be.true;

      const after = await program.account.vaultState.fetch(vaultStatePda);
      expect(after.pendingWithdrawShares.toNumber()).to.equal(0);
      expect(after.pendingWithdrawCapital.toNumber()).to.equal(0);
      expect(after.nextUnfulfilledWithdrawId.toNumber()).to.equal(
        requestId.toNumber() + 1
      );

      const activeInfo = await provider.connection.getAccountInfo(
        PublicKey.findProgramAddressSync(
          [Buffer.from("withdraw_active"), lpUser.publicKey.toBuffer()],
          program.programId
        )[0]
      );
      expect(activeInfo).to.be.null;
    });

    it("cancelWithdrawRequest — returns escrowed LP shares", async () => {
      const cancelUser = Keypair.generate();
      const sig = await provider.connection.requestAirdrop(
        cancelUser.publicKey,
        2 * LAMPORTS_PER_SOL
      );
      await provider.connection.confirmTransaction(sig, "confirmed");

      const cancelUsdc = (
        await getOrCreateAssociatedTokenAccount(
          provider.connection,
          admin,
          mint,
          cancelUser.publicKey
        )
      ).address;
      await mintTo(
        provider.connection,
        admin,
        mint,
        cancelUsdc,
        admin.publicKey,
        sharedWithLifecycle ? BigInt(3_000_000_000) : RAW_50
      );
      const cancelLp = (
        await getOrCreateAssociatedTokenAccount(
          provider.connection,
          admin,
          lpMint,
          cancelUser.publicKey
        )
      ).address;

      const cancelDepositUsdc = sharedWithLifecycle
        ? new BN(2_000_000_000)
        : new BN(5_000_000);

      await syncNavAndRun((navSync) =>
        program.methods
          .lpDeposit(cancelDepositUsdc, new BN(0))
          .preInstructions([navSync])
          .accountsPartial({
            user: cancelUser.publicKey,
            userUsdc: cancelUsdc,
            vaultToken: vaultTokenAta,
            lpMint,
            userLp: cancelLp,
            tokenProgram: TOKEN_PROGRAM_ID,
          })
          .signers([cancelUser])
          .rpc()
      );

      const cancelShareBalance = new BN(
        (await getAccount(provider.connection, cancelLp)).amount.toString()
      );
      const reqShares = cancelShareBalance.div(new BN(5));
      expect(reqShares.gt(new BN(0))).to.be.true;
      const st0 = await program.account.vaultState.fetch(vaultStatePda);
      const reqId = st0.nextWithdrawRequestId;

      await syncNavAndRun((navSync) =>
        program.methods
          .requestWithdraw(reqShares)
          .preInstructions([navSync])
          .accountsPartial({
            user: cancelUser.publicKey,
            vaultState: vaultStatePda,
            vaultToken: vaultTokenAta,
            lpMint,
            userLp: cancelLp,
            lpEscrow,
            tokenProgram: TOKEN_PROGRAM_ID,
            systemProgram: SystemProgram.programId,
          })
          .signers([cancelUser])
          .rpc()
      );

      const lpBefore = (await getAccount(provider.connection, cancelLp)).amount;

      await program.methods
        .cancelWithdrawRequest()
        .accountsPartial({
          user: cancelUser.publicKey,
          vaultState: vaultStatePda,
          withdrawRequest: withdrawRequestPda(reqId),
          lpEscrow,
          userLp: cancelLp,
          tokenProgram: TOKEN_PROGRAM_ID,
        })
        .signers([cancelUser])
        .rpc();

      const lpAfter = (await getAccount(provider.connection, cancelLp)).amount;
      expect(lpAfter - lpBefore).to.equal(BigInt(reqShares.toString()));

      const st1 = await program.account.vaultState.fetch(vaultStatePda);
      expect(st1.pendingWithdrawShares.toNumber()).to.equal(0);
      expect(st1.nextUnfulfilledWithdrawId.toNumber()).to.equal(
        reqId.toNumber() + 1
      );
    });
  });
});
