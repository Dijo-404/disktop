# Recovery tests

`journal.test.mjs` kills the real engine (`disktop __engine`) partway through a list of targets and reads
the journal back through the same `journal-reconcile` operation Disktop itself uses.

It asserts that an interrupted record never reads as complete; that no item is left
claiming to be running once reconciliation has looked at it; that nothing left its original
path without the journal accounting for it; and that reconciling twice changes nothing the
second time. One case runs an action to completion, so the others cannot pass by the engine
simply failing. Other cases kill a hardlink replacement and check that every name still
holds the right bytes, and kill a move and check that every source is in place or in Trash
and that nothing half-written has a published name. The rest cover a manager command that
never reported back, the item reasons against the schema, and a torn end of the journal file.

Every tree lives under the system temporary directory and holds nothing but fixture
bytes. Run them with `npm run test:recovery`, which is part of `npm run check`.
