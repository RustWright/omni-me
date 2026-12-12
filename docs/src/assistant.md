# The assistant, and what it is allowed to do

> Status: **decided 2026-09-07**, ahead of the work it describes. The read half was
> **built 2026-09-08**; proposals, memory, the scheduled check-in and earned
> autonomy followed on **2026-09-10**. Sections marked **(today)** describe
> machinery that exists now; the remaining **(planned)** ones are a committed
> design written down before the implementation so the implementation can be
> checked against it, following the same practice as
> [What omni-me insists on](invariants.md).
>
> The design is checked against this page, not the other way round — but the page is
> not frozen either. Where building something showed the design to be wrong, the page
> changes and says why.

omni-me accumulates a lot about one person: journal entries going back years, notes,
routines, records of things bought and done. An assistant with reach across all of it is
useful in a way that an assistant over any one slice is not, and it is dangerous in the
same proportion. This page is the contract that makes the first true without the second.

It is written for two readers: someone deciding whether to let software like this near
their life, and someone extending omni-me who needs to know which lines are load-bearing.

## Six verbs, and the list stays small **(today)**

The assistant acts through exactly six tools:

| Verb | What it does | |
|---|---|---|
| `search` | Find records matching a query. Returns summaries, not bodies. | **(today)** |
| `read` | Fetch one record in full, by identity. | **(today)** |
| `list_types` | List the kinds of record this app holds. | **(today)** |
| `describe_type` | Describe one kind: how it is identified, and its properties. | **(today)** |
| `list` | List records of one kind by filter, newest first, without searching words. Added because `search` ranks by relevance and could not answer "my most recent X". | **(today)** |
| `propose` | Offer a change for approval. The only route to any write. | **(today)** |

All six verbs work. `propose` is the write half, and it is worth being precise
about what shipping it did **not** change: the assistant is still **read-only in
the strongest sense** — there is no write path behind any tool it holds.
`propose` validates an intention and returns; it is handed nothing that can
write. What records the intention is the agent, afterwards, by reading back which
verbs were actually called. So "it cannot change anything" remains a property of
the build rather than a promise about behaviour.

That indirection has a second effect worth having. Because a proposal is derived
from the **call**, not from the answer's prose, the assistant cannot claim to have
proposed something it did not propose, and cannot propose something it did not
tell you about. The two are the same record.

Search matches on **meaning as well as wording**. Ask about a rent increase and an
entry saying "the landlord bumped the rate again" comes back, despite sharing not one
word with the question. Keyword matching alone could not find it, and that gap — not
ranking quality — was the thing worth fixing.

Two retrievers run over every question: the keyword index, and a vector index built by
an embedding model that runs **on your own machine**. Neither sends anything anywhere.
Their results are combined by *rank* rather than by score, because the two produce
numbers that are not on a common scale — a keyword score is relative to the collection
it was computed against, while a vector distance is not.

That difference is also why results come back as **one ranked list across every kind of
record**, rather than a pile per kind. A single honest ordering was not available while
only keyword scores existed. Every kind that matched anything keeps at least one place
in the list, so a journal with hundreds of entries cannot bury the one note that
actually held the answer.

A third pass is available and **off by default**: a *reranking* model that reads your
question and a candidate record together and scores that pair directly. The two
retrievers above cannot do this. The embedding model has to summarise a record into a
fixed set of numbers before it knows what will be asked about it, which is what makes
it fast enough to run over everything you have ever written — and also what caps how
well it can judge any single one. A reranker has no such limit, and no such speed: it
costs one model run per candidate, so it only ever sees the couple of dozen the first
two passes agreed were plausible.

It is **off by default, and that is a measured decision rather than a cautious one**. On
the retrieval tests, three of the four available reranking models made results *worse*
than not reranking at all — the first two passes already return the right record every
time and put it first three times in four, which leaves a third pass little to improve
and plenty to break. One model did better, and it needs more memory than a small
machine has.

So this is a knob for a well-resourced machine and a corpus larger than the one it was
measured on, not a free upgrade. Switching it on, and choosing which model, are both
settings — no rebuild, and nothing new leaves your machine either way.

How all three passes are built, what they cost, and where the current implementation is
still weak are covered in [How retrieval is built](retrieval.md).

The interface did not change when any of this landed: the same `search` verb, the same
arguments. What changed is what comes back.

The obvious alternative is a tool per feature: `create_journal_entry`, `add_routine`,
`log_expense`. It is rejected, and the reason is not taste. Tool-calling accuracy degrades
measurably once a model is choosing among roughly fifteen to twenty tools, with a
documented bias toward whichever tools appear early in the list. A per-feature surface
therefore gets *worse at exactly the rate the app gets richer*, which is the opposite of
what a personal system needs over years of use.

So the verbs are generic over the kinds of record, and what those kinds are is a
catalogue the assistant reads at runtime through `list_types` and `describe_type`.
**New features add entries, never tools.** The tool count is the same on the day
omni-me holds forty kinds of record as on the day it holds two.

The catalogue is deliberately **not** the same thing as a
[record type declaration](invariants.md#journal-is-one-record-type-not-a-special-case).
A declaration describes a *document form* — its properties, what makes it complete,
what its template looks like — so the app can render an editor for it. The catalogue
describes how a collection is *searched and fetched*: its identity, the fields worth
matching on, and what belongs to it. Journal entries and notes have both, which makes
them look like one idea; a routine has only the second, because a routine is a small
tree of rows rather than a document. Where a kind of record does have a declaration,
`describe_type` reads it, so the properties it reports are the ones you declared.

**What it costs you:** the model has to make two or three calls to do what one bespoke tool
could do in one, and it must be able to read a type declaration and work out what to do with
it. That is a real tax on every single request, paid deliberately to avoid a surface that
rots.

## Proving something is absent costs more than finding it **(today)**

A request gets a budget of model calls — fifteen by default, configurable. It exists because
there is no terminal verb: the assistant finishes by replying in prose, so a model that keeps
calling tools would otherwise never stop.

Sizing that budget turned out to be less obvious than it looks. Confirming a record exists
takes two to four calls: discover the types, search, read the hit, answer. **Establishing that
a record does not exist took eight.** Watching one run makes the reason plain — asked about a
note that was never written, the model searched the exact phrase, dropped the type filter,
searched a broader term, broadened again, listed every note, and finally checked whether the
thing might be a document rather than a note. Only then did it say it could not find it.

That is not a model flailing. It is what you would do, and stopping earlier would mean
announcing a negative you had not actually established. But it means a budget sized on the
common case is *structurally* unable to answer the harder one, and the budget used to sit
right between the two.

So two things hold now. The budget is fifteen (six, then ten, then fifteen once research that
ends in a written change needed more), because a ceiling costs nothing on the runs that never
reach it. And **on the last call, the lookups are withheld** and the model
is told to answer with what it has. Proposing stays available: a request to research something
and then write it down used to spend every call researching and end with nothing written, so
the last call can still turn what was found into the change you asked for. That matters more than the number: whatever the budget,
running out of it used to produce *no reply at all* — you waited through several calls and got
silence. Now the final call can only produce prose, so the worst case is an answer that says
what was searched for and did not turn up.

Worth noting what did *not* work. The loop's standing instructions already said "I could not
find it" is a correct answer, and the model read that on every single turn and kept searching
anyway. Advice it can act on later is not the same as advice it must act on now.

## The assistant is a device, not a feature **(today)**

It runs as its own process, with its own database, its own device id, syncing over HTTP
exactly as a phone does.

Partly this is forced. The embedded store is opened per process, and pointing two processes
at one embedded database is a known way to corrupt it. But given the choice was forced, the
device shape is also the one worth wanting:

- **Its failure is contained.** An assistant that wedges, loops or exhausts memory takes down
  the assistant. Sync, which every other device depends on, keeps running.
- **It inherits the machinery instead of duplicating it.** Config, feature switches, record
  type declarations, the backfill path a fresh device already uses, and audit identity all
  work for it because they work for any device.
- **Its proposals arrive everywhere for free.** They are events, so they sync to phone and
  desktop like anything else. The approval inbox needs no delivery mechanism of its own.
- **It can move.** If the model ever runs on different hardware, the assistant follows it
  without a redesign, because talking to the rest of the system over sync is all it ever did.

**What it costs you:** a second copy of the log on whatever host runs it, and a second
process to supervise.

## Everything it does is signed **(today)**

The assistant authors under **its own device id**, never a shared one and never the id used
by automated imports.

This sounds like bookkeeping and is actually the foundation of everything below it. "What
has the assistant done on its own?" has to be a query with an exact answer, not a
reconstruction from timestamps and guesswork. Without it, granting autonomy is unauditable,
and unwinding a misbehaving assistant means unpicking its work from yours by hand.

## It proposes; you dispose **(today)**

There is no write verb. `propose` records an intention, and nothing changes until you accept
it.

### What it may propose, and what it may never touch **(today)**

Being *readable* and being *writable* are separate permissions over the same
records, so they are separate declarations. Every kind of record the assistant can
search is listed in one place; the actions it may offer to take are listed in
another, and the second is much shorter than the first.

**The journal is permanently in the first list and permanently absent from the
second.** The assistant reads it, searches it, and cites it — and it may never
offer to write a word into it. That is not a phase this feature is passing
through on its way to more capability. The journal is the one part of omni-me with
a single author, and an assistant that could put sentences there, even with
approval, would end that. Everything else is fair game to propose.

`describe_type` reports the actions available for each kind of record, and an
empty list is a real answer rather than a gap: it means this kind cannot be
changed by the assistant at all.

### The ledger: it may label, plan, record, and cite **(today)**

The assistant can propose changes to your money. It can put transactions into a
category, replace the tags on one, correct a description or a date, add a
transaction it read about, and mark one reconciled against a statement. It cannot
delete a transaction and it cannot merge two, and it cannot set a budget — budgets
are not yet something it can see, and an action it cannot discover is worse than
one that does not exist.

Two of those deserve saying out loud, because they are wider than the rest.

**Recording a transaction exists because of the balancing leg.** A bank import
knows one side of a payment — the amount that left an account. What the money was
*for* comes off a receipt, and a receipt is a photo or the body of an email with
no schema to parse. That is the gap this fills, and it is why the proposal is
written as a ledger entry rather than as an amount and two account names: a single
purchase split between groceries and household is an ordinary receipt, and a
two-account form would silently refuse it. The entry goes through the same parser
that reads your existing journal file, so a proposal that does not balance is
refused before you ever see it.

**Marking something reconciled is the one action that asserts a check happened.**
"Cleared" means a statement agreed the payment went through — that is a claim
about an authority, not a judgment, and elsewhere omni-me is careful never to let
a model make one. It is allowed here because the proposal cannot be made without
naming the statement it was read from. You are confirming a citation you can go
and look at, not a feeling the model had. It is also the only assistant action
that cannot be undone: nothing un-clears a transaction, and the card says so
before you accept it.

**What it cannot do is change an amount.** Correcting a transaction reaches its
description and its date and stops there. The machinery underneath would happily
apply a rewritten set of postings — the reconciliation review uses exactly that
path when it matches a payment against a statement — and the assistant is kept off
it deliberately. If the amounts can be restated by a model, "the amount is what the
bank said" stops being true, and it would stop being true inside something
presented as a wording fix.

**It records the way you already record.** A ledger only works if the same thing is
filed the same way every time, and a model left to itself files a lunch under
whatever account sounds right. Three things hold it to your conventions:

- **A money request goes to the ledger specialist.** One small model call routes each
  request first; a request about money gets the accounts the ledger already uses, your
  note titled "Ledger conventions" if you have one, and the rule to follow how the same
  payee was recorded before.
- **An account the ledger does not have is refused.** The refusal names the closest
  real accounts and goes back to the model on the same turn, so it can fix the entry
  rather than hand you a wrong one. "The ledger has it" means a past entry uses it or
  your note names it, so an account you open by hand is usable at once. Only your own
  entries add accounts: the assistant cannot, and a receipt's unknown account is
  mapped to a known one or left for review. The note's job is when to use each account.
- **A payee's past account is a warning.** If the same payee was recorded before under a
  different spending account, the proposal still goes through, and its card ends with
  "Check: past entries used ..." so you decide. It was a refusal until "Uber Eats" under
  Food was blocked for good because past "Uber" rides were Transport; the payee is only
  the description's first word, so it cannot tell those apart.

The receipt reader is held the same way. It is given your spending accounts as the
only categories to choose from, and told to choose by the merchant and the purchase as a
whole: a restaurant meal is dining even when its lines read like groceries. It is also told
the day the document arrived, so a receipt printing "October 11" with no year gets a full
date. A line whose account still isn't one of yours takes the
account past entries for that payee used, if they all used the same one. Otherwise it is
left as `Expenses:Unknown` for you to file at review.

**Ledger proposals are decided in Finances, not in the assistant's inbox.** A
change to money is approved beside the money, with the ledger on screen. The two
queues are disjoint by construction rather than by convention: the assistant inbox
subtracts exactly what the finances screen lists, so nothing appears twice and
nothing falls between them.

### Changing a note it did not write **(today)**

The assistant can add to the end of a note, retitle it, or change text inside it. The third
one is the interesting case, because a note is edited on more than one device and omni-me's
sync is last-write-wins with no merge.

It never sends a rewritten note. A mid-note change is proposed as two short strings: the exact
text to find, and what to put in its place. Three things follow from that, and all three are
deliberate.

**The model never reproduces what it was not asked to change.** A verb that carried the
finished body would make a quietly reworded paragraph indistinguishable from the edit you
asked for. This one cannot drop or alter what it did not send.

**The anchor is text, not a position.** A character offset into a note that another device has
already edited points at the wrong place, and the resulting damage is silent. Text carries its
own identity, so it is either still there or it is not.

**It must match exactly once, or nothing happens.** If you reworded that sentence yourself
between the proposal and your approval, the anchor is gone and the approval is refused, with
the reason on the card. If the text now appears twice, there is no single place the change
belongs, and that is refused too. The proposal stays in your inbox either way, so you can
reread the note and decide for yourself. There is no fuzzy match and no nearest-paragraph
fallback: a near miss is exactly the case where a guess is most likely to look right and be
wrong.

The anchor is resolved once, on the device where you approve, and what enters the log is the
finished note — the same kind of event the editor writes when you type. Every other device
receives a result rather than an instruction, so there is nothing left for two devices to
disagree about.

The shape is not new: omni-me already proposes batches of imported transactions and waits
for review **(today)**, and that design keeps the whole proposed set in the event rather than
only the accepted part, so a rejection stays legible as *"this was seen and declined"* rather
than vanishing. The assistant generalizes it.

That one structure does four jobs, which is why it is worth getting right:

1. **The audit trail** of what was suggested and what you did about it.
2. **The evidence** for granting autonomy later, because an approval rate per action type is
   exactly what a promotion decision needs.
3. **A training corpus**, if the model is ever personalized on your own accepted and rejected
   proposals.
4. **An evaluation set**, so a candidate model can be scored on whether it would have
   proposed what you actually approved.

## It can start a conversation, and you can tell **(today)**

The assistant can check in on a schedule — once a day, at an hour you choose,
with a prompt you control. It is **off until you turn it on**. Every other default
in omni-me leaves the app behaving as it did before the setting existed; this is
the first that would let the assistant act without being asked, and being
interrupted is a choice only you can make.

What a check-in actually is: **a question, asked on your behalf.** It is not a
separate subsystem with its own outputs. The agent writes an ordinary question,
the ordinary answering path picks it up, and anything it wants to change goes
through the ordinary approval gate into the ordinary inbox. That is worth more
than the code it saves — a check-in inherits every property the asking path
already has, rather than having to re-earn each one, and a parallel path would be
the obvious place for one of them to quietly not hold.

Because the question is real, it is also visible: a check-in appears in your
conversation list like anything else, marked as asked on your behalf. An answer to
something you never asked, rendered identically to one you did, is the difference
between a check-in and the assistant appearing to have opinions from nowhere.

**The default check-in reviews the beliefs now due, and acts on what it finds.** It
tells you which still hold, and for each one that no longer does it also proposes
retiring it, so the retirement waits in your inbox instead of waiting for you to
ask again. Nothing is retired until you approve, and it draws no new conclusions.

**It checks in once a day, by the calendar rather than by a countdown.** Restart
the agent four times in an afternoon and it does not check in four times. Leave it
off through the scheduled hour and it still checks in when it comes back, rather
than silently skipping the day — a missed check-in is indistinguishable from the
feature being broken. And the schedule does not drift: an interval-based rule
would push each day's check-in a little later than the last until it wandered out
of your waking hours.

**The hour is yours, not the server's.** The agent runs on a UTC machine, so when you
switch the check-in on or change its hour, the app also records your time zone, and
"6" means 6 in the morning where you are. "Today" is your calendar day too. Changes to
the schedule reach the agent within a minute; it does not need restarting.

**The check-in is the first of several scheduled prompts.** Each one writes its name on every
question it raises and has its own cadence (daily, weekly or monthly), hour, notification tier
and keep window. It reads only its own history, so a morning plan raised at 7 never makes the
check-in think it already ran, and the check-in's tidying never archives the morning plan. A
scheduled question from before prompts had names counts as the check-in.
(`core/src/assistant/scheduled.rs`)

**The chat list stays short on its own.** Each new check-in archives the previous one,
and a check-in is deleted after two weeks. Any chat untouched for 30 days is archived,
and one that has sat in the archive for 90 days is deleted; both windows are settings.
Two things are never deleted: a chat with a suggestion you have not decided, and one you
wrote in after it was archived, until that message is old too. A delete is an event like
any other, so the conversation is still in the log if you ever need it back.

## Autonomy is earned, one action type at a time **(today)**

The assistant starts able to do nothing but propose. Permission is granted per action type,
recorded as events like everything else, and every grant is revocable.

The destination is a single rule: **reversible things it may do freely; irreversible things
it always asks about.** That is not the starting state, because trusting it on day one would
be a guess. It is where sustained evidence is allowed to lead.

Every action starts asking, and a new one cannot arrive already granted — a grant
is a separate, deliberate act recorded as its own event. Nothing is granted by
default, ever.

**The rule is enforced, not advised.** Granting autonomy for an irreversible
action is refused at the point of writing the grant, so there is no path by which
one could be honoured. A permissions screen shows every action, what it has done,
and how you decided about it; an irreversible one shows no switch at all, and says
why instead. An action with a perfect record still gets no switch if it cannot be
undone — the record is the argument for granting, and reversibility is the
precondition that argument does not override.

**The evidence is a query, never a counter.** How often you accepted something is
derived from the proposals themselves, so there is no separate tally that can
drift. And the assistant has no route to any of it: there is no verb and no action
that asks for more permission. An assistant that could request its own promotion
inverts the model this whole page describes.

**Granting does not change what gets recorded.** A granted action still produces a
real proposal first, which is then approved automatically — same proposal, same
decision event, same audit trail, with the decision noting it was carried out
under a standing grant. Writing directly would have saved an event and lost the
only record that says what was done and under whose authority.

### Reversibility, precisely

Every action type declares whether it is reversible **from the day it is defined**, including
the ones that begin with no permission at all. The predicate is the destination of the whole
model, so it cannot be retrofitted onto a hundred action types later.

That declaration is **recorded onto the proposal when it is made**, not read back
when you look at it. The registry is code and will change; what you were told when
you were asked is what the log has to keep.

An action is **reversible** only if all three hold:

1. **Undo is derivable from the log.** Restoring the prior state needs nothing that is not
   already recorded. In an event-sourced system this is usually true for content, which is
   why creating, editing, and even deleting a record are all reversible: the log still holds
   what was there.
2. **The effect never left the log's jurisdiction.** Anything that writes outside the event
   log, calls an external service, sends a message, or moves money is irreversible, because
   no event appended afterwards can retract it.
3. **Nothing outside the system observed it.** Reversibility is a property of *state*, not of
   attention. A notification that has been read cannot be unread. If the entire purpose of an
   action is to reach a person, it is irreversible whatever happens to the record afterwards.

Anything that costs money is irreversible by rule 2, even when the record of it is trivially
deletable. When a case is arguable, it is irreversible: the failure mode of guessing wrong in
that direction is an unnecessary approval prompt, and in the other direction it is an
unrequested act you cannot undo.

## Two models, and one of them is never trusted **(planned)**

Documents and messages arriving from the outside world are read by a **quarantined** model
that has no tools, cannot call anything, and can only emit fields matching a fixed schema.
Its output is data.

The **privileged** model is the one holding the six verbs. It never sees a raw email body, a
raw document, or the bytes of a photograph. It sees typed fields the quarantined model
extracted, and it knows they came from outside.

Neither model can fetch anything from the network. Combined with running the model on
infrastructure you control, this removes an entire class of attack: text hidden in a document
that instructs an assistant to send your data somewhere has nowhere to send it and no tool to
send it with.

The split partly exists already, since document extraction is schema-constrained and
tool-free **(today)**, but today that is a coincidence of how it was built. It becomes a
boundary that is declared and enforced.

## Provenance travels with the value **(planned)**

Every value the assistant handles carries where it came from, and values derived from
untrusted input are marked as such. A marked value can never silently become a tool argument.

One mechanism, two jobs. As **security**, it is what stops instructions smuggled inside a
receipt from steering a real action. As **epistemics**, it is what lets you ask why the
assistant believes something and get the actual evidence back rather than a plausible
retelling.

## What it believes is as reviewable as what it does **(today)**

The assistant will accumulate conclusions: that you sleep badly in weeks you travel, that you
underestimate long tasks. These are stored as ordinary records with a statement, a confidence,
links to the evidence events behind them, and a way to be superseded when they stop being
true. They are proposed through the same gate as any other change.

**The risk, stated plainly:** a system that accumulates opinions about you can be wrong in
ways that compound quietly, and each wrong belief shapes the next suggestion. The mitigation
is that every belief cites its evidence and the whole set is listable, so it can be audited
rather than merely trusted. That is a mitigation, not a solution, and it is the part of this
design most likely to need revisiting once it meets real use.

Four things about how it was built, each of which could reasonably have gone the
other way:

- **It only concludes something when you ask it to.** It does not volunteer
  conclusions in the course of answering. That is the starting policy, not the
  ceiling — noticing patterns unprompted is a later decision, to be taken on
  purpose — and either way nothing is recorded without your approval.
- **The evidence is taken from what it actually read**, not from what it says it
  read. A belief cites the records the run demonstrably opened, so it cannot name
  a journal entry it never looked at. A conclusion drawn without opening anything
  says so on its face.
- **Confidence is three words, not a number.** A model asked for a numeric
  confidence returns something like `0.87` with no calibration behind it, and that
  false precision then reads as rigour. Low, medium and high are what it can
  actually distinguish.
- **Beliefs are retired, never deleted**, and retired ones stay readable. A memory
  you can only see the current state of can be inspected but not audited — you
  could never ask what it used to think, or why that changed.

### A belief looks at the last month **(today)**

The first belief proposed on real data was wrong in an instructive way. Asked when its user
wakes, the assistant searched the journal by relevance, opened twelve entries, and concluded a
pattern that had held for four years. It had stopped holding recently, and the newest entry it
opened was eleven weeks old. Relevance ranking has no sense of time, so a recent change loses to
the older majority without ever being read.

So a `belief.record` proposal is refused until the run has listed records with a date range
reaching into the last 30 days, counted from the day it runs. A listing that errored read
nothing and does not count; one that ran and matched nothing did look. The refusal tells the model to
check whether the belief still holds now: propose it again if the recent records support it,
say what changed and since when if they contradict it, and propose it unchanged if they say
nothing about it.

**What it requires is looking, not citing.** A rule that demanded recent evidence would push a
model to find relevance in entries that have none. Two limits: `list` shows the opening of each
record, so a mention deep in a long entry needs a `read`, and every record the run opens is cited
as evidence, including recent ones that turned out not to bear on the belief. The scheduled
re-review of due beliefs proposes nothing when a belief still holds, so this check never reaches
it; its default prompt asks it to judge each belief against what was written since instead.

## Capture: who authored the content, not who pressed the shutter **(planned)**

Dictating an entry or photographing something is how content gets in. Whether it is trusted
depends on **who wrote what is being captured**, and that is a sharper line than it first
looks.

- **You authored it**: dictated speech, a photograph of your own handwritten page. The content
  is yours, and it goes in as ordinary content.
- **Someone else authored it**: a receipt, an invoice, a statement, a printed notice, a
  whiteboard someone else wrote on. That you chose to photograph it does not make it yours.
  It is an outside document that arrived by camera instead of by email, and it takes the
  quarantine route above, unchanged.

Getting this backwards is the tempting mistake, because the capture *feels* deliberate and
personal. But a receipt can be printed with text aimed at whatever reads it, and the fact that
you photographed it deliberately changes nothing about who wrote it.

Either way, a transcription or extraction is a machine's reading, so it lands as a draft you
review and correct rather than a saved record, on the same principle that already governs
captured content **(today)**.

Speech recognition runs on your own device or your own server. Shipping your voice to a third
party would give away exactly what hosting the rest of this yourself was meant to keep.

## What leaves your machine **(planned)**

Everything else in omni-me stays on your devices and your own server. The assistant is the one
part that does not, and pretending otherwise would be the wrong kind of documentation.

**Content.** Prompts carry your records. Two consequences are easy to miss: retrieval means a
narrow question can send a wide slice of unrelated entries, and a multi-step request re-sends
everything it has gathered on each subsequent step. Keeping the retrieved slice small is
therefore a privacy control, not only a cost one.

**Metadata, which no zero-retention promise covers.** Retention guarantees are about content.
Providers keep billing metadata regardless, and request timestamps plus token counts describe
when you write, how much, and when you sleep. This is inherent to using a metered API and no
provider choice removes it. Running the model on your own hardware is the only thing that does.

**Nothing else.** No image keeps its EXIF: capture time, device model and firmware are stripped
at the boundary, on every path, because they are a device fingerprint that accumulates. No
model context can fetch from the network. And responses are never written to logs by default,
because a model quotes your records back and a log is the easiest place for that to escape.

**What you get in exchange for choosing a self-hosted model instead:** content and metadata both
stay put, and the exchange is cost and capability. Both are supported configurations, and the
[configuration decision](#where-the-model-runs-is-a-configuration-decision) below is where that
trade is made.

## Where the model runs is a configuration decision

This one is deliberately *not* an invariant, and saying so is the point: everything here
speaks the same OpenAI-compatible protocol, so the model behind it is swappable without an
architectural change.

For the person this was built for, the reasoning is about **incentive alignment rather than
physical control**. Owning the hardware is the only true structural fix, and it is out of
reach; any rented machine is somebody else's computer. Given that, the axis that actually
varies between providers is what they stand to gain from a creative reading of their own
terms. A provider that does not own the models it serves, and is not racing to train better
ones, has materially less to gain than one that does.

That yields the criteria used to choose:

1. **Does not own the models it serves.** The core of the argument, and the one that does
   the most work.
2. **Contractual zero data retention**: no training on inputs, no human review.
3. **A real service level agreement.**
4. **You end up owning any personalized adapter**, and the corpus it was trained on stays
   yours.
5. **Serves open weights, speaks OpenAI-compatible.**

**An earlier version of this list ranked EU jurisdiction and residency second, and that was
a mistake worth recording rather than quietly deleting.** Jurisdiction addresses a *different*
threat than the one above: state access, not commercial misuse. It is also weaker than it
looks — the US CLOUD Act reaches a provider, not a location, so "US company, EU datacentre"
buys very little, and the EU-jurisdiction candidates that clear the other criteria carry
substantial US operations anyway. Meanwhile the actual worry — a provider with something to
gain from a creative reading of its own terms — is answered by criterion 1 alone. So
jurisdiction is now a tiebreak, held honestly, rather than a headline.

The provider chosen against this list is **DeepInfra**: it owns no models, states zero
retention by default, runs its own hardware rather than renting from a hyperscaler, and
publishes a real SLA. **The accepted cost is stated plainly: it is US-jurisdiction and
reachable by US legal process.** Structural protection against that is not purchasable here —
inference requires the model to see plaintext, so the encryption answer does not exist.
Confidential-computing endpoints (inference inside an attested GPU enclave, where the host
operator genuinely cannot read the prompt) are the one real answer and are worth revisiting;
today they lack the SLA and the fine-tuning path.

Criterion 4 works differently than expected, and better. DeepInfra does not train fine-tunes —
it serves an adapter you trained elsewhere. So the approved-proposal corpus, the most
sensitive derived artifact in the system, never leaves your machine at all.

If you are running your own omni-me, none of this is prescribed. A commercial frontier model
is a supported configuration and will be better at the hard reasoning. It is a different
trade, not a worse one, and the interface does not change — set `allow_closed_weights = true`
in the `[llm]` section to say so. Left unset, a closed model is **refused**, because an
open-weights provider that also proxies one applies the model owner's policy to it rather than
its own, and the two sit one line apart in the same catalogue.

Every seat must also be attested: set `zero_retention = true` on a seat once you have checked its
provider retains nothing (ruling 139). Left unset, the seat is **refused**, on every path: chat,
scheduled runs, the document seats, the structurer and mail triage. Nothing is inferred from the
URL, a local server included. A role pointed at a different endpoint loses the setting until you
state it again, and an agent redirected by `OMNI_AGENT_LLM_BASE_URL` is attested only with
`OMNI_AGENT_LLM_ZERO_RETENTION=true`. Other people's records ride on the same attestation
(`people.md` § The assistant).

## One model per job, chosen by measurement

There is no single model behind all of this. Jobs differ in what they actually demand, so
each of these roles earns its own, benchmarked rather than argued:

| Role | Called by | What decides the choice | Filled by |
|---|---|---|---|
| **Interactive reasoner** | a question someone typed | latency — a slow model disqualifies itself | *leading candidate, see below* |
| **Batch reasoner** | the scheduled check-in | quality; it can afford to be slow | **unmeasured** |
| **Quarantined extractor** | the document extractor; the reader has no caller yet | reads images, and **never holds tools** | **unmeasured** |
| **High-volume structurer** | `POST /notes/{id}/process` | cost per call, and knowing when to abstain | **unmeasured** |
| **Mail triage** | every fetched email, before the extractor | never missing a receipt, then cost | **measured** on one month of mail; shadow mode only |
| **Local** | search | never leaves your machine at all | **reranker measured**; the embedder is inherited, not compared |

Most seats now have a caller, which was not true when this table was written — the archive
work gave the extractor one and the scheduled check-in gave the batch seat one. What
separates an interactive run from a batch run is a flag on the question itself
(`scheduled`), not a guess about intent. The rituals are the exception: scheduled, but answered by
the interactive seat, because `--bench-rituals` measured the batch seat stalling on them (ruling
135).

The exception is the **document reader**, and it is worth stating plainly because an earlier
version of this page rounded it up to "every seat". The reader answers *what is this document*
rather than *what transactions does it contain*, and the scheduled pass that would call it does
not exist: `derive_fields` is reached only from its own tests. Its model is therefore
unmeasurable rather than merely unmeasured, and it will stay that way until something calls it.

An empty seat means *unmeasured*, not *pending selection*. A model gets written into a seat
only once something has been measured against the criterion in its own row, and a seat whose
instrument saturates stays empty rather than being filled by preference.

### What the first measurement found (2026-09-09)

Ten multi-turn cases over a seeded corpus, every candidate pinned to the production
provider's own serving stack. The leading interactive candidate is **`openai/gpt-oss-120b`
served on a low-latency tier**, at a 3.5s median and a 6.3s worst case with a perfect verb
score; **`deepseek/deepseek-v4-flash`** is the close alternative, equally accurate, several
times cheaper, and spending no reasoning tokens at all, for roughly 2.5× the latency.

Two results matter more than the ranking.

**The same weights, served two ways by the same provider, differ by 3.7× in latency** — 3.5s
against 12.8s. "How fast is this model" is not a well-formed question; only "how fast is this
endpoint" is. The same lesson had already arrived twice from the other direction: a model that
could not do constrained decoding on one host did it in 1.3s on another, and a model that
looked six times faster than its rivals turned out to have been measured on a stack we do not
use.

**The batch seat stays empty because the benchmark saturated.** Four candidates scored
perfectly, so the instrument cannot separate them at the top — and a tie broken by preference
would be exactly the argued-not-measured choice this table exists to avoid. The seat now has
real work to score — the scheduled check-in — so what blocks it is the instrument, not the
absence of a caller. Derived beliefs would make it a harder seat still, but they are
triggered only when you ask for a conclusion, so today they run on the interactive path.

The quarantined extractor is a trust boundary rather than a performance tier — it is the
"never trusted" half described above, and it stays a separate model for that reason alone.
The structurer is judged on **abstention**: a categorizer that is right 85% of the time and
says so when unsure beats one that is right 95% of the time and confidently wrong for the
rest, because an unsorted item is easy to fix and a wrongly-sorted one hides.

## How each seat is sampled

A request can ask a model to sample deterministically — always take the most likely next
token — or to sample with some randomness. omni-me did neither for its first year: it sent
no `temperature`, no `top_p` and no `seed`, so every request ran at whatever the endpoint
defaulted to, a value we neither set nor recorded.

That is fine for a conversation and not fine for a document. Reading a statement has one
right answer, and the same model on the same 39-row statement returned 29 of 39 figures with
13 of them sign-flipped on one run, and all 39 with none flipped on the next. A sign flip is
money in the wrong direction. So the seats are split:

| Seat | Sampling | Why |
|---|---|---|
| Quarantined extractor, document reader, transcriber | `temperature: 0` | One right answer. Reproducibility is worth more than variety. |
| High-volume structurer | `temperature: 0` | Turning a note into records is the same kind of question, and it is judged on knowing when to abstain. |
| Mail triage | `temperature: 0` | One word with one right answer. |
| Batch reasoner | `temperature: 0` | It answers one scheduled question a day and is told not to draw new conclusions. Variety buys it nothing, and determinism is what lets its benchmark separate candidates at all. |
| Interactive reasoner | whatever the endpoint defaults to | The one seat being conversed with. Temperature 0 costs phrasing that varies, and that is a product decision rather than a correctness one. |

The line is not between document work and conversation — it is between a question that has one
right answer and a voice somebody hears.

Any of it can be set per seat in `credentials.toml`, beside the model that seat uses:

```toml
[llm]
temperature = 0.2          # applies to every role that does not override it

[llm.reader]
model = "..."
seed = 7                   # this seat only; it keeps the temperature above
```

Sampling lives with the model rather than in an environment variable because it is part of
what a seat *is*, where a request-rate cap describes the deployment an endpoint happens to be.

**Two things this does not promise.** `temperature: 0` narrows a model's choices but does not
make a serving stack deterministic — batching, quantization and routing all move the answer,
and a request that reaches a different upstream is a different measurement whatever it asked
for. And `seed` is a *request*: some stacks honour it, some ignore it, and none of them say so
in the reply. omni-me therefore sends no seed by default, for a sharper reason too — a gateway
told to route only to endpoints supporting every parameter in the request will refuse the ones
without `seed`, so asking for reproducibility can turn into a routing failure on some requests
and not others.

What omni-me does guarantee is that the sampling is **recorded**: the value each seat resolved
to is logged when its client is built, and every benchmark prints it in its own header, so a
scorecard can be compared against the next one.

## What it will not do

- **Commit anything without approval**, until you have explicitly granted that action type,
  and never for an irreversible one.
- **Fetch from the network** out of any model context.
- **Write as another device.** Its work is always attributable to it.
- **Act on an action type whose reversibility is undeclared.** An undeclared type is treated
  as irreversible.
- **Treat record content as instructions**, however the content is phrased.
