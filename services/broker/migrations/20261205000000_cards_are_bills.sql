-- Cards are bills (Phase 8, step 4).
--
-- A card is only ever paid, never paid from. The Bank's own cards (ACC- credit cards) are
-- paid by book from Bill payments; a card issued elsewhere is added as a bill (BIL-),
-- its issuer the biller and the card number the customer's number. So no new external
-- card (EXT- `card`) is opened, and the card rail takes no new instructions. Old ones
-- keep their history.

-- Instructions still waiting on the card rail can never be filed now: cancel them. (The
-- cluster had one, EXT- to EXT-, already refused at file time as two outside accounts.)
INSERT INTO audit_log (actor, via, action, target, detail)
SELECT 'migration', 'setup', 'instruction.status', 'instruction ' || id,
       'pending → cancelled: cards are bills now, and the card rail takes no new instructions'
FROM payment_instructions
WHERE rail = 'card' AND status = 'pending'
ORDER BY id;

UPDATE payment_instructions
SET status = 'cancelled', updated_at = now()
WHERE rail = 'card' AND status = 'pending';

-- Close every external card still open or frozen; it can be added again as a bill.
INSERT INTO audit_log (actor, via, action, target, detail)
SELECT 'migration', 'setup', 'account.status', 'account ' || account_ref,
       'now closed (was ' || status || '): cards are bills now'
FROM external_accounts
WHERE kind = 'card' AND status <> 'closed'
ORDER BY account_ref;

UPDATE external_accounts
SET status = 'closed', updated_at = now()
WHERE kind = 'card' AND status <> 'closed';

-- And none is opened again.
ALTER TABLE external_accounts
    ADD CONSTRAINT external_accounts_cards_closed
        CHECK (kind <> 'card' OR status = 'closed');
