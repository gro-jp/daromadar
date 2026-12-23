# Round 3 decisions (override earlier briefs). Findings: findings2.txt (its first part is a report; the [blocker]/[major]/[minor] entries count). Fix every one as its fix says; where it offers a choice:
S1 (owned task): runtime-owned detached task plus drop guard and RAII "returned", as the fix says. Read crates/zaamin-core/src/worker/execute.rs for what zaamin really does.
S2 (liveness): the three-part liveness; step 1 in the same process waits for all three.
S3 (lost outcome): keep AttemptEnd/TurnResult in the registry entry until committed, retry in place, AND the sticky durable fact written with revoke_turn_token, read by 10.1 before step 5. Remaining crash gap (death between marker and that write) is stated in spec 14 INV-12/SEC-INJ-11.
S4 (both seen): receipt carries `refusal_seen`; Fail(Refused) whenever set; violation still decides kill, uncertified, audit.
S5 second init after Closed: closed-gate paragraph only; name the compared fields while Open (exclude `model`? keep only fields of the gate table plus session_id; a different `model` alone is not a violation but a warning).
S6 drop the CHECK; the column means "attempt closed to admission" for all providers; say so in spec 13.
S7 ask_user: gets the `executing` marker like IdempotentWrite and is never aborted after it; class in 16 §5.2 stays unless the marker rule needs the class, then say which.
S8 shutdown or lease loss with prompt_sent=false: no end_turn, attempt abandoned, reservation released, attempt k+1. Owner cancel: `interrupted`. Not counted in turns_used when prompt_sent=false.
