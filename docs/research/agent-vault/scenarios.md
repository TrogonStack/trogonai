# Agent Vault scenarios

Each command has at least one scenario. Rejections produce no event.

## OpenAgentVault

```gherkin
Scenario: Owner opens a vault
  Given project "proj_1" exists
  And principal "person_1" has no open vault in that project
  When person_1 opens an agent vault
  Then AgentVaultOpened is recorded with owner_principal_id person_1

Scenario: Reject a second open vault for the same owner and project
  Given person_1 already has an open vault in proj_1
  When person_1 opens another agent vault
  Then the command is rejected
  And no event is recorded
```

## AddLogin

```gherkin
Scenario: Owner saves a login
  Given an open vault owned by person_1
  When person_1 adds a login for login.example.com with a password
  Then LoginReserved is recorded with websites and a profile_id
  And the password is not on the event

Scenario: Reject a login with no website
  Given an open vault
  When person_1 adds a login with an empty website list
  Then the command is rejected
  And no event is recorded
```

## AddEnvironmentSecret

```gherkin
Scenario: Owner saves OPENAI_API_KEY
  Given an open vault with no live OPENAI_API_KEY
  When person_1 adds environment secret OPENAI_API_KEY
  Then EnvironmentSecretReserved is recorded with variable_name OPENAI_API_KEY
  And the secret value is not on the event

Scenario: Reject a duplicate live variable name
  Given OPENAI_API_KEY is already live in the vault
  When person_1 adds OPENAI_API_KEY again
  Then the command is rejected
```

## AddPaymentCard

```gherkin
Scenario: Owner starts card capture
  Given an open vault
  When person_1 adds a card from a capture handle
  Then PaymentCardReserved is recorded
  And PAN and CVV are not on the event
```

## AddContact

```gherkin
Scenario: Owner saves contact info
  Given an open vault
  When person_1 adds a contact profile
  Then ContactReserved is recorded with profile_id
  And VaultItemActivated follows
  And contact field values are not on the events
```

## StoreVaultItemSecret

```gherkin
Scenario: Secret store accepts login material
  Given LoginReserved for item_1
  When the Secret Store stores the password
  Then VaultItemSecretStored is recorded with secret_ref and secret_version

Scenario: Secret store fails
  Given EnvironmentSecretReserved for item_2
  When the Secret Store cannot write
  Then VaultItemWriteAborted is recorded
  And the item never becomes Active
```

## TokenizePaymentCard and RecordPaymentCardVerification

```gherkin
Scenario: Processor tokenizes and verifies a card
  Given PaymentCardReserved for item_3
  When the processor returns a token and reports the card valid and active
  Then PaymentCardTokenized is recorded with last_four and expiry
  And PaymentCardVerified is recorded
  And PAN is not on either event

Scenario: Processor rejects the card
  Given PaymentCardTokenized for item_3
  When the processor reports the card inactive
  Then PaymentCardRejected is recorded
```

## ActivateVaultItem

```gherkin
Scenario: Activate a stored environment secret
  Given VaultItemSecretStored for item_2
  When activation runs
  Then VaultItemActivated is recorded

Scenario: Reject activation of an unverified card
  Given PaymentCardReserved with no PaymentCardVerified
  When activation runs
  Then the command is rejected
```

## Contact fill with a structured address

```text
Scenario: Agent fills a contact form and submits it
  Given a contact with address lines, city, region, postal code and country PT
  And a live grant for contact_fill
  When the agent requests a use on an exact origin with submit true
  Then the worker types each value into its autocomplete field
  And presses Enter in the form that holds them, and the attempt records submit

Scenario: Submit is refused for a login use
  When the agent requests a login use with submit true
  Then the request is refused with SUBMIT_NOT_APPLICABLE
```

## ReplaceVaultItemSecret

```gherkin
Scenario: Owner replaces a password
  Given an active login
  When person_1 submits a new password
  Then VaultItemSecretReplaced is recorded with the new secret_version
  And the new password is not on the event
```

## ReviseVaultItemHint

```gherkin
Scenario: Owner tells the bot when to use an item
  Given an active item
  When person_1 revises the usage hint
  Then VaultItemHintRevised is recorded
```

## DisableVaultItem and EnableVaultItem

```gherkin
Scenario: Owner disables an item
  Given an active item
  When person_1 disables it
  Then VaultItemDisabled is recorded
  And RequestVaultItemUse for that item is later rejected

Scenario: Owner re-enables an item
  Given a disabled item
  When person_1 enables it
  Then VaultItemEnabled is recorded
```

## DestroyVaultItem and CompleteVaultItemDestruction

```gherkin
Scenario: Owner destroys a disabled item
  Given a disabled item
  When person_1 destroys it
  Then VaultItemDestructionScheduled is recorded
  And after secret material is gone VaultItemDestroyed is recorded

Scenario: Reject destroy of an active item
  Given an active item
  When person_1 destroys it
  Then the command is rejected
```

## GrantVaultUse and RevokeVaultUseGrant

```gherkin
Scenario: Owner grants an agent login use
  Given an active login
  When person_1 grants agent_9 login_sign_in
  Then VaultUseGranted is recorded

Scenario: Administrator revokes a grant
  Given an active grant
  When the project administrator revokes it
  Then VaultUseGrantRevoked is recorded
```

## RequestVaultItemUse

```gherkin
Scenario: Agent requests a granted login
  Given an active grant for agent_9 and item_1
  When the agent session requests login_sign_in
  Then VaultUseAttemptStarted is recorded
  And the password is not returned to the agent

Scenario: Reject use without a grant
  Given no grant for agent_9 and item_1
  When the agent session requests use
  Then the command is rejected
```

## CompleteLoginSignIn

```gherkin
Scenario: Trusted fill signs in
  Given VaultUseAttemptStarted for login_sign_in
  When the fill processor signs into the website
  Then LoginSignedIn is recorded
  And the agent result contains no password

Scenario: Site rejects the login
  Given VaultUseAttemptStarted for login_sign_in
  When the site rejects the credentials
  Then LoginSignInFailed is recorded
```

## CompleteEnvironmentSecretBind

```gherkin
Scenario: Sandbox binds a masked env secret
  Given VaultUseAttemptStarted for environment_bind
  When the lease receives a sentinel for OPENAI_API_KEY
  Then EnvironmentSecretBound is recorded with lease_id
  And the real value is not in the guest environment
```

## CompleteContactFill

```gherkin
Scenario: Trusted fill enters contact fields
  Given VaultUseAttemptStarted for contact_fill
  When the fill processor completes the form
  Then ContactFilled is recorded
```

## CompletePaymentCardCharge

```gherkin
Scenario: Processor charges a verified card
  Given VaultUseAttemptStarted for card_charge
  When the processor charges the token
  Then PaymentCardCharged is recorded with amount and currency
  And PAN and CVV are absent
```

## CloseAgentVault

```gherkin
Scenario: Close an empty vault
  Given an open vault with no live items
  When the owner or administrator closes it
  Then AgentVaultClosed is recorded

Scenario: Reject close while items remain
  Given an open vault with a live item
  When close is requested
  Then the command is rejected
```

## Views

```gherkin
Scenario: Vault list after three active items
  Given LoginReserved, EnvironmentSecretReserved, ContactReserved
  And each item is Active
  When VaultItemList is read
  Then All shows 3
  And Logins, Contact info, and Env secrets each show 1
  And no secret value is present

Scenario: Attempt view after a failed sign-in
  Given LoginSignInFailed for attempt_1
  When VaultUseAttemptView is read
  Then the outcome is failed
  And the reason is present
  And the password is absent
```
