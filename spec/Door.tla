-------------------------------- MODULE Door --------------------------------
\* counter-examples: DoorOld DoorEqualRank DoorOwnBan DoorHoldForever DoorGrowBlind=WithinCap
\* also-green: DoorCap1 DoorLimit DoorGrow
\* anchored-by: crates/admit-decide/src/lib.rs a_waiting_request_gets_a_plan_whenever_one_exists
\* covers: crates/admit/src/ crates/admit-decide/src/
\* seconds: 600
(***************************************************************************)
(* The memory door's waiting rules (admit DESIGN.md section 12), checked   *)
(* over EVERY job configuration of the constant size.                      *)
(*                                                                         *)
(* Each job takes one unit of memory; Cap units exist. A job is a lease    *)
(* (memory held by nothing that works: its owner can release it) or a      *)
(* worker. A worker finishes on its own, unless it ENDS ONLY AFTER other   *)
(* jobs (after[j]): the 19/12/2026 load probe ended only with its pass,    *)
(* and the pass only after its own build, which waited for the probe.      *)
(*                                                                         *)
(* A waiting request makes room by stopping ONE holder (yield_plan):       *)
(*  - never a lease a held job needs (`needs`, marked once admitted);      *)
(*  - a lease, any time;                                                   *)
(*  - a yielding worker of a lower rank;                                   *)
(*  - OwnLastResort: the request's own needs only when nothing else would  *)
(*    do; without it, never (the rule that hung the door on 19/12).        *)
(*                                                                         *)
(* Strict: a job that ends only after another ranks STRICTLY below it   *)
(* (the owner's declaration: admit cannot see that relation). The pass    *)
(* itself is not modelled: a request never counts its own ancestors.      *)
(* Found by this model on 19/12: inheriting the parent's rank through the *)
(* environment would ALSO raise the probe to the pass's rank, the same    *)
(* deadlock at equal ranks; the rank is handed to what the parent waits   *)
(* for (its build), never to every child.                                *)
(*                                                                         *)
(* Checked: no deadlock AND Termination (every run ends). Negative checks: *)
(* DoorOld.cfg (the rules of 19/12) MUST fail, or this proves nothing.     *)
(*                                                                         *)
(* Limit (the Trinity, 20/12/2026, `wait-limit-s`): a waiting request may  *)
(* GIVE UP, keeping nothing; the holder keeps the room. DoorLimit.cfg runs   *)
(* the FAULTY rules of 19/12 with it: every run must still end (the limit   *)
(* alone rules out an endless wait), while DoorOld, without it, fails.      *)
(*                                                                         *)
(* Reclaim (20/12/2026, `hold-limit-s`, idle for every job): NOTHING HOLDS *)
(* THE ROOM FOREVER. A worker may be ENDLESS (a server, a VM, a hung job:  *)
(* it never finishes on its own and never promised to yield). With Reclaim *)
(* any held worker, idle or overtime, whatever its rank and consent, is    *)
(* stoppable; one that never promised to restart goes for good. Assumed:  *)
(* a finite worker finishes once it runs (strong fairness: it finishes    *)
(* within hold-limit-s; no worker is ever spared by name).              *)
(* DoorHoldForever.cfg (no Reclaim, no Limit) MUST fail: an endless worker *)
(* that never yields keeps a request waiting forever.                     *)
(*                                                                         *)
(* Growth (23/12/2026, `Hold::grow`): a held worker may take a SECOND unit *)
(* while it runs ("room": one is free and no waiting request matters as   *)
(* much). DoorGrow.cfg: still within the machine, every run still ends.   *)
(* DoorGrowBlind.cfg ("blind": free or not) MUST pass the capacity.       *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Jobs, Cap, OwnLastResort, Strict, Limit, Reclaim, Growth

\* big: the held workers that grew (two units each).
VARIABLES st, rank, yields, lease, needs, after, endless, big

vars == <<st, rank, yields, lease, needs, after, endless, big>>

Held == {j \in Jobs : st[j] = "held"}
Free == Cap - Cardinality(Held) - Cardinality(big)

\* A job a held worker still needs is never stopped (admit `.needs` mark).
Needed(c) == \E h \in Held : ~lease[h] /\ c \in needs[h]

Stoppable(c, w) ==
    /\ st[c] = "held"
    /\ c # w
    /\ ~Needed(c)
    /\ \/ lease[c]
       \/ yields[c] /\ rank[c] < rank[w]
       \/ Reclaim

Own(c, w) == c \in needs[w]

\* The holders yield_plan may stop for w: others first, own needs last.
Plan(w) ==
    LET others == {c \in Jobs : Stoppable(c, w) /\ ~Own(c, w)}
        owns   == {c \in Jobs : Stoppable(c, w) /\ Own(c, w)}
    IN  IF others # {} THEN others
        ELSE IF OwnLastResort THEN owns ELSE {}

\* One job's declaration, built job by job (TLC enumerates a product: building it
\* per job keeps it at 61 choices a job, not hundreds of millions in all).
\* A lease has no rank, need, dependency nor yield of its own; a worker names at
\* most ONE job it needs and ONE it ends after (the 19/12 cycle has one of each).
Opt == {{}} \cup {{k} : k \in Jobs}
Base == [rank : {0}, yields : {FALSE}, lease : {TRUE}, needs : {{}}, after : {{}}, endless : {FALSE}]
        \cup {r \in [rank : 0..2, yields : BOOLEAN, lease : {FALSE}, needs : Opt, after : Opt, endless : BOOLEAN] :
                \* admit refuses a job that ends only after another unless it yields.
                /\ r.after # {} => r.yields
                \* An endless worker never promised to yield (a build that yields always ends).
                /\ r.endless => (~r.yields /\ r.after = {})}

Init ==
    \E cf \in [Jobs -> Base] :
        /\ \A j \in Jobs : j \notin cf[j].needs /\ j \notin cf[j].after
        \* Only a lease is needed.
        /\ \A j \in Jobs : \A k \in cf[j].needs : cf[k].lease
        \* A job ends only after a WORKER (a lease never ends: it is given back).
        /\ \A j \in Jobs : \A k \in cf[j].after : ~cf[k].lease
        \* `after` has no cycle (a job waiting for itself is a declaration error).
        /\ \A j, k \in Jobs : ~(k \in cf[j].after /\ j \in cf[k].after)
        \* Strict: what a job ends after outranks it (otherwise only never above it).
        /\ \A j \in Jobs : \A k \in cf[j].after :
               IF Strict THEN cf[j].rank < cf[k].rank ELSE cf[j].rank <= cf[k].rank
        /\ Cardinality({j \in Jobs : cf[j].lease}) <= Cap
        /\ rank   = [j \in Jobs |-> cf[j].rank]
        /\ yields = [j \in Jobs |-> cf[j].yields]
        /\ lease  = [j \in Jobs |-> cf[j].lease]
        /\ needs  = [j \in Jobs |-> cf[j].needs]
        /\ after  = [j \in Jobs |-> cf[j].after]
        /\ endless = [j \in Jobs |-> cf[j].endless]
        \* Nobody ends only after an endless worker.
        /\ \A j \in Jobs : \A k \in cf[j].after : ~cf[k].endless
        /\ big    = {}
        /\ st     = [j \in Jobs |-> IF cf[j].lease THEN "held" ELSE "wait"]

\* Admitted when room is free and no waiting request outranks it.
Admit(j) ==
    /\ st[j] = "wait"
    /\ Free >= 1
    /\ \A k \in Jobs : st[k] = "wait" => rank[k] <= rank[j]
    /\ st' = [st EXCEPT ![j] = "held"]
    /\ UNCHANGED <<rank, yields, lease, needs, after, endless, big>>

\* A worker ends once every job it ends after is over.
Finish(j) ==
    /\ st[j] = "held"
    /\ ~lease[j]
    /\ ~endless[j]
    /\ \A k \in after[j] : st[k] \in {"done", "gone"}
    /\ st' = [st EXCEPT ![j] = "done"]
    /\ big' = big \ {j}
    /\ UNCHANGED <<rank, yields, lease, needs, after, endless>>

\* A waiting request without room stops one holder of its plan: a lease is
\* released for good, a yielding worker goes back to wait (its owner relaunches),
\* a worker that never promised to yield is stopped for good (`admit run` exits 5).
Yield(w) ==
    /\ st[w] = "wait"
    /\ Free < 1
    /\ \E c \in Plan(w) :
         /\ st' = [st EXCEPT ![c] = IF lease[c] \/ ~yields[c] THEN "gone" ELSE "wait"]
         /\ big' = big \ {c}
    /\ UNCHANGED <<rank, yields, lease, needs, after, endless>>

\* The Trinity (wait-limit-s): a request still waiting past its limit gives up and
\* keeps nothing ("gone"); no holder is touched, whoever holds the room keeps it.
GiveUp(w) ==
    /\ Limit
    /\ st[w] = "wait"
    /\ st' = [st EXCEPT ![w] = "gone"]
    /\ UNCHANGED <<rank, yields, lease, needs, after, endless, big>>

\* A running worker near its ceiling takes one more unit (`Hold::grow`).
Grow(j) ==
    /\ Growth # "no"
    /\ st[j] = "held"
    /\ ~lease[j]
    /\ j \notin big
    /\ Growth = "room" => Free >= 1 /\ \A k \in Jobs : st[k] = "wait" => rank[k] < rank[j]
    /\ big' = big \cup {j}
    /\ UNCHANGED <<st, rank, yields, lease, needs, after, endless>>

\* Over: no request left waiting, no finite worker left running (leases and
\* endless workers may stay held: nobody waits for their room).
Over == \A j \in Jobs : st[j] # "wait" /\ (~lease[j] /\ ~endless[j] => st[j] \in {"done", "gone"})

Rest == Over /\ UNCHANGED vars

Next == \/ \E j \in Jobs : Admit(j) \/ Finish(j) \/ Yield(j) \/ GiveUp(j) \/ Grow(j)
        \/ Rest

\* The limit is a clock: a request waiting again and again reaches it (strong
\* fairness), however the other steps go. Without Limit, GiveUp is never enabled.
Spec == Init /\ [][Next]_vars /\ WF_vars(Next) /\ \A j \in Jobs : SF_vars(GiveUp(j)) /\ SF_vars(Finish(j))

\* Liveness: every run ends with no worker left (no deadlock, no endless yield loop).
Termination == <>Over

\* Safety: never more held than the machine has.
WithinCap == Cardinality(Held) + Cardinality(big) <= Cap
=============================================================================
