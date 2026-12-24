defmodule DurableNats.NondeterminismError do
  @moduledoc """
  Raised when a durable function does not match the journal of its stored run.

  `kind` tells the mismatches apart:

    * `:identity` - a call does not match the identity of the child stored under
      the same ID; `expected` and `found` are identities
    * `:args` - the call matches the stored child but its encoded arguments
      differ; `expected` and `found` are SHA-256 hex digests. Children stored
      before digests were recorded are not checked
    * `:unconsumed` - the function returned while stored children remain past
      the last position it claimed; `child_id` is the first one, `expected` is
      its identity and `found` is `"returned"`

  The worker releases the task instead of settling the promise, so a corrected
  deploy can resume the run.
  """

  defexception [:child_id, :expected, :found, kind: :identity]

  @impl true
  def message(%{kind: :args, child_id: child_id, expected: expected, found: found}) do
    "nondeterminism at #{child_id}: arguments changed, expected digest #{expected}, found #{found}"
  end

  def message(%{kind: :unconsumed, child_id: child_id, expected: expected, found: found}) do
    "nondeterminism at #{child_id}: stored #{expected} was never reached, function #{found}"
  end

  def message(%{child_id: child_id, expected: expected, found: found}) do
    "nondeterminism at #{child_id}: expected #{expected}, found #{found}"
  end
end
