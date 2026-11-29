--------------------------- MODULE TeamAuthRefresh ---------------------------
\* A signed-in Card checks its saved session while the Slippy worker runs.
\* A worker auth rejection can arrive while the Card's check is in flight.

VARIABLES auth, check, worker, active, workerNeedsReauth, cursorPresent, cachePresent, outcome

vars == <<auth, check, worker, active, workerNeedsReauth, cursorPresent, cachePresent, outcome>>
TerminalErrors == {"Refresh", "Denied", "Verification"}
Member == auth = "SignedIn"

Init ==
    /\ auth = "SignedIn"
    /\ check = "Scheduled"
    /\ worker = "Running"
    /\ active = TRUE
    /\ workerNeedsReauth = FALSE
    /\ cursorPresent = TRUE
    /\ cachePresent = TRUE
    /\ outcome = "None"

StartCheck ==
    /\ check \in {"Scheduled", "Retry"}
    /\ check' = "InFlight"
    /\ outcome' = "None"
    /\ UNCHANGED <<auth, worker, active, workerNeedsReauth, cursorPresent, cachePresent>>

CompleteCheck(result, schedule) ==
    /\ check = "InFlight"
    /\ check' = schedule
    /\ outcome' = result
    /\ UNCHANGED <<auth, worker, active, workerNeedsReauth, cursorPresent, cachePresent>>

RevokeFromCheck(error) ==
    /\ Member
    /\ check = "InFlight"
    /\ auth' = "NeedsReauth"
    /\ check' = "Idle"
    /\ worker' = IF worker = "Running" THEN "Stopping" ELSE worker
    /\ active' = FALSE
    /\ outcome' = error
    /\ UNCHANGED <<workerNeedsReauth, cursorPresent, cachePresent>>

WorkerReject ==
    /\ worker = "Running"
    /\ ~workerNeedsReauth
    /\ workerNeedsReauth' = TRUE
    /\ active' = FALSE
    /\ worker' = "Stopping"
    /\ outcome' = "Refresh"
    /\ UNCHANGED <<auth, check, cursorPresent, cachePresent>>

PaneObserveReauth ==
    /\ Member
    /\ workerNeedsReauth
    /\ auth' = "NeedsReauth"
    /\ check' = IF check = "InFlight" THEN "Stale" ELSE "Idle"
    /\ workerNeedsReauth' = FALSE
    /\ active' = FALSE
    /\ UNCHANGED <<worker, cursorPresent, cachePresent, outcome>>

DiscardStaleCheck ==
    /\ check = "Stale"
    /\ check' = "Idle"
    /\ UNCHANGED <<auth, worker, active, workerNeedsReauth, cursorPresent, cachePresent, outcome>>

CleanUp ==
    /\ worker = "Stopping"
    /\ worker' = "Stopped"
    /\ active' = FALSE
    /\ cursorPresent' = FALSE
    /\ cachePresent' = FALSE
    /\ UNCHANGED <<auth, check, workerNeedsReauth, outcome>>

Next ==
    \/ StartCheck
    \/ CompleteCheck("Verified", "Scheduled")
    \/ CompleteCheck("Service", "Retry")
    \/ CompleteCheck("Cancelled", "Retry")
    \/ \E error \in TerminalErrors : RevokeFromCheck(error)
    \/ WorkerReject
    \/ PaneObserveReauth
    \/ DiscardStaleCheck
    \/ CleanUp

Spec == Init /\ [][Next]_vars /\ WF_vars(CleanUp) /\ WF_vars(PaneObserveReauth)

TypeOK ==
    /\ auth \in {"SignedIn", "NeedsReauth"}
    /\ check \in {"Scheduled", "Retry", "InFlight", "Stale", "Idle"}
    /\ worker \in {"Running", "Stopping", "Stopped"}
    /\ active \in BOOLEAN
    /\ workerNeedsReauth \in BOOLEAN
    /\ cursorPresent \in BOOLEAN
    /\ cachePresent \in BOOLEAN
    /\ outcome \in TerminalErrors \cup {"None", "Verified", "Service", "Cancelled"}

TransientOutagePreservesSessionAndRetry ==
    outcome = "Service" /\ ~workerNeedsReauth /\ Member =>
        worker = "Running" /\ active /\ cursorPresent /\ cachePresent /\ check = "Retry"

CancellationPreservesSessionAndRetry ==
    outcome = "Cancelled" /\ ~workerNeedsReauth /\ Member =>
        worker = "Running" /\ active /\ cursorPresent /\ cachePresent /\ check = "Retry"

InactiveOnceWorkerNeedsReauth ==
    workerNeedsReauth => (~active /\ worker # "Running")

AuthFailureRevokesSession ==
    outcome \in TerminalErrors =>
        ((auth = "NeedsReauth" /\ check \in {"Stale", "Idle"}) \/ workerNeedsReauth)
        /\ ~active /\ worker # "Running"

RevokedMemberIsCleanedUp ==
    (auth = "NeedsReauth" \/ workerNeedsReauth) ~>
        (auth = "NeedsReauth" /\ worker = "Stopped" /\ ~active /\ ~cursorPresent /\ ~cachePresent)
=============================================================================
