defmodule DurableNats.WireTest do
  use ExUnit.Case, async: true

  alias DurableNats.Wire

  test "worker subjects match the shared full-origin routing vectors" do
    cases =
      __DIR__
      |> Path.join("../../../../../conformance/routing_subjects.json")
      |> File.read!()
      |> Jason.decode!()

    for entry <- cases do
      origin = String.duplicate(entry["text"], entry["repeat"]) <> entry["suffix"]
      assert DurableNats.Client.worker_subject(origin) == entry["workerSubject"]
    end
  end

  test "invalid UTF-8 cannot truncate a worker group to another group's subject" do
    assert_raise UnicodeConversionError, fn ->
      DurableNats.Client.worker_subject(<<"ops", 255, "east">>)
    end
  end

  describe "version/0" do
    test "returns the correct version string" do
      assert Wire.version() == "2026-04-01"
    end
  end

  describe "normalize_value/1" do
    test "returns empty map for nil" do
      assert Wire.normalize_value(nil) == %{}
    end

    test "returns empty map for non-map" do
      assert Wire.normalize_value("string") == %{}
      assert Wire.normalize_value(42) == %{}
    end

    test "returns empty map for empty map" do
      assert Wire.normalize_value(%{}) == %{}
    end

    test "returns empty map when data is empty string" do
      assert Wire.normalize_value(%{"data" => ""}) == %{}
    end

    test "returns empty map when headers is empty map" do
      assert Wire.normalize_value(%{"headers" => %{}}) == %{}
    end

    test "preserves non-empty data" do
      result = Wire.normalize_value(%{"data" => "hello"})
      assert result == %{data: "hello"}
    end

    test "preserves non-empty headers" do
      result = Wire.normalize_value(%{"headers" => %{"x" => "y"}})
      assert result == %{headers: %{"x" => "y"}}
    end

    test "drops empty data but keeps non-empty headers" do
      result = Wire.normalize_value(%{"data" => "", "headers" => %{"k" => "v"}})
      assert result == %{headers: %{"k" => "v"}}
    end

    test "keeps both when both non-empty" do
      result = Wire.normalize_value(%{"data" => "d", "headers" => %{"k" => "v"}})
      assert result == %{data: "d", headers: %{"k" => "v"}}
    end
  end

  describe "coerce_int64/1" do
    test "returns 0 for nil" do
      assert Wire.coerce_int64(nil) == 0
    end

    test "passes through integers unchanged" do
      assert Wire.coerce_int64(1_700_000_000_000) == 1_700_000_000_000
      assert Wire.coerce_int64(0) == 0
    end

    test "parses quoted integer strings" do
      assert Wire.coerce_int64("1700000000000") == 1_700_000_000_000
      assert Wire.coerce_int64("0") == 0
    end

    test "returns 0 for unparseable strings" do
      assert Wire.coerce_int64("not-a-number") == 0
      assert Wire.coerce_int64("") == 0
    end
  end

  describe "normalize_promise/1" do
    test "returns nil for nil" do
      assert Wire.normalize_promise(nil) == nil
    end

    test "returns nil for non-map" do
      assert Wire.normalize_promise("string") == nil
    end

    test "fills defaults for missing fields" do
      p = Wire.normalize_promise(%{"id" => "p1", "state" => "pending"})
      assert p.id == "p1"
      assert p.state == "pending"
      assert p.timeoutAt == 0
      assert p.createdAt == 0
      assert p.tags == %{}
      assert p.param == %{}
      assert p.value == %{}
      refute Map.has_key?(p, :settledAt)
    end

    test "coerces int64 string timestamps" do
      p =
        Wire.normalize_promise(%{
          "id" => "p1",
          "state" => "resolved",
          "timeoutAt" => "1700086400000",
          "createdAt" => "1700000000000",
          "settledAt" => "1700000000000",
          "tags" => %{},
          "param" => %{},
          "value" => %{}
        })

      assert p.timeoutAt == 1_700_086_400_000
      assert p.createdAt == 1_700_000_000_000
      assert p.settledAt == 1_700_000_000_000
    end

    test "excludes settledAt when absent" do
      p = Wire.normalize_promise(%{"id" => "p1", "state" => "pending"})
      refute Map.has_key?(p, :settledAt)
    end

    test "preserves settlementSeq as an optional integer" do
      assert Wire.normalize_promise(%{"id" => "p1", "settlementSeq" => 7}).settlementSeq == 7

      assert Wire.normalize_promise(%{"id" => "p1", "settlementSeq" => "7"}).settlementSeq ==
               7

      for value <- [nil, "not-a-number"] do
        promise = Wire.normalize_promise(%{"id" => "p1", "settlementSeq" => value})
        refute Map.has_key?(promise, :settlementSeq)
      end

      refute Map.has_key?(Wire.normalize_promise(%{"id" => "p1"}), :settlementSeq)
    end
  end

  describe "normalize_task/1" do
    test "returns nil for nil" do
      assert Wire.normalize_task(nil) == nil
    end

    test "fills defaults" do
      t = Wire.normalize_task(%{"id" => "t1", "state" => "acquired"})
      assert t.version == 0
      assert t.resumes == []
      refute Map.has_key?(t, :ttl)
      refute Map.has_key?(t, :pid)
    end

    test "coerces ttl string" do
      t = Wire.normalize_task(%{"id" => "t1", "state" => "acquired", "ttl" => "30000"})
      assert t.ttl == 30_000
    end

    test "preserves attempt as an optional integer" do
      assert Wire.normalize_task(%{"id" => "t1", "attempt" => 3}).attempt == 3
      assert Wire.normalize_task(%{"id" => "t1", "attempt" => "3"}).attempt == 3

      for value <- [nil, "not-a-number"] do
        task = Wire.normalize_task(%{"id" => "t1", "attempt" => value})
        refute Map.has_key?(task, :attempt)
      end

      refute Map.has_key?(Wire.normalize_task(%{"id" => "t1"}), :attempt)
    end
  end

  describe "normalize_schedule/1" do
    test "returns nil for nil" do
      assert Wire.normalize_schedule(nil) == nil
    end

    test "fills defaults and coerces timestamps" do
      s =
        Wire.normalize_schedule(%{
          "id" => "s1",
          "cron" => "0 * * * *",
          "promiseId" => "p-{{.id}}",
          "promiseTimeout" => "60000",
          "promiseParam" => %{},
          "promiseTags" => %{},
          "createdAt" => "1700000000000",
          "nextRunAt" => "1700002800000"
        })

      assert s.promiseTimeout == 60_000
      assert s.createdAt == 1_700_000_000_000
      assert s.nextRunAt == 1_700_002_800_000
      refute Map.has_key?(s, :lastRunAt)
    end
  end

  describe "settled?/1" do
    test "pending is not settled" do
      refute Wire.settled?(%{state: "pending"})
    end

    test "resolved is settled" do
      assert Wire.settled?(%{state: "resolved"})
    end

    test "rejected is settled" do
      assert Wire.settled?(%{state: "rejected"})
    end
  end
end
