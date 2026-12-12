defmodule DurableNats.WireVectorsTest do
  use ExUnit.Case, async: true

  alias DurableNats.{Codec, ConnectTransport, Wire}

  @conformance_dir Path.expand("../../../../../conformance", __DIR__)

  defp json_roundtrip(value) do
    value |> Jason.encode!() |> Jason.decode!()
  end

  defp default_for("timeoutAt"), do: 0
  defp default_for("param"), do: %{}
  defp default_for("tags"), do: %{}

  @wire @conformance_dir |> Path.join("wire_vectors.json") |> File.read!() |> Jason.decode!()
  @transport @conformance_dir
             |> Path.join("transport_vectors.json")
             |> File.read!()
             |> Jason.decode!()
  @legacy @conformance_dir
          |> Path.join("legacy/wire_scenario_legacy.json")
          |> File.read!()
          |> Jason.decode!()

  describe "wire_vectors.json value reader" do
    for test_case <- @wire["valueVectors"] do
      @test_case test_case

      test @test_case["id"] do
        expected = @test_case["elixirSdk"]
        assert expected["action"] == "accept"

        normalized =
          @test_case["json"]
          |> Wire.normalize_value()
          |> json_roundtrip()

        assert normalized == expected["normalized"]
      end
    end
  end

  describe "wire_vectors.json codec reader" do
    for test_case <- @wire["codecVectors"] do
      @test_case test_case

      test @test_case["id"] do
        expected = @test_case["elixirSdk"]
        value = @test_case["value"] |> Wire.normalize_value()

        case Codec.decode_safe(value) do
          {:ok, decoded} ->
            case expected["decode"] do
              "empty" ->
                assert decoded == nil

              "value" ->
                assert decoded == expected["decoded"]

              other ->
                flunk("expected #{other}, got value #{inspect(decoded)}")
            end

          {:error, _exception} ->
            assert expected["decode"] == "error"
        end
      end
    end

    test "encodes with base64url without padding and nil as an empty map" do
      assert Codec.encode(%{a: 1}) == %{data: "eyJhIjoxfQ"}
      assert Codec.encode(nil) == %{}
      assert Codec.encode("héllo") == %{data: "ImjDqWxsbyI"}
    end
  end

  describe "wire_vectors.json response reader" do
    for test_case <- @wire["responseVectors"] do
      @test_case test_case

      test @test_case["id"] do
        expected = @test_case["readers"]["elixirSdk"]

        cond do
          @test_case["id"] == "structured-connect-error" ->
            actual =
              ConnectTransport.reconstruct_response(
                "promise.register_callback",
                "c-connect",
                @test_case["httpStatus"],
                @test_case["httpBody"]
              )

            assert actual.head.status == expected["status"]
            assert actual.head.version == expected["version"]
            assert actual.data == expected["data"]

          @test_case["id"] == "malformed-json" ->
            assert_raise Jason.DecodeError, fn -> Jason.decode!(@test_case["rawText"]) end
            assert expected["envelope"] == "reject"

          true ->
            decoded = Wire.decode_response(@test_case["envelope"])
            assert expected["envelope"] == "accept"

            if Map.has_key?(expected, "status") do
              assert decoded.head.status == expected["status"]
            end

            if Map.has_key?(expected, "version") do
              assert decoded.head.version == expected["version"]
            end

            if Map.has_key?(expected, "data") do
              assert decoded.data == expected["data"]
            end

            if Map.has_key?(expected, "revision") do
              assert decoded.data["inventoryRevision"] == expected["revision"]
            end

            if @test_case["id"] == "unknown-fields" do
              assert Map.has_key?(decoded, "futureTop") == expected["topLevelPreserved"]
              assert Map.has_key?(decoded, :futureTop) == expected["topLevelPreserved"]

              assert Map.has_key?(decoded.data, "futureData") ==
                       expected["dataUnknownPreserved"]

              promise = Wire.normalize_promise(decoded.data["promise"])

              assert Map.has_key?(promise, :futurePromise) ==
                       expected["promiseUnknownPreserved"]

              assert Map.has_key?(promise.param, :futureParam) ==
                       expected["promiseUnknownPreserved"]
            end

            if @test_case["id"] == "null-param-in-promise" do
              promise = Wire.normalize_promise(decoded.data["promise"])
              assert promise.param == expected["param"]
            end
        end
      end
    end
  end

  describe "wire_vectors.json argument digests" do
    for test_case <- @wire["digestVectors"] do
      @test_case test_case

      test @test_case["id"] do
        assert @test_case["portable"] == false
        assert Codec.digest(@test_case["args"]) == @test_case["digests"]["elixirSdk"]
      end
    end
  end

  describe "record vectors" do
    for test_case <- @wire["recordVectors"],
        test_case["engine"]["action"] == "accept" do
      @test_case test_case

      test "#{@test_case["id"]} keeps the optional field absent or integral" do
        record = normalize_record(@test_case["record"], @test_case["json"])

        assert_optional_value(
          record,
          @test_case["engine"]["field"],
          @test_case["engine"]["value"]
        )
      end
    end

    for test_case <- @wire["recordVectors"],
        test_case["record"] == "task",
        test_case["engine"]["action"] == "reject",
        String.starts_with?(test_case["id"], "task-retry-") or
          String.starts_with?(test_case["id"], "task-parking-") do
      @test_case test_case

      test "#{@test_case["id"]} is rejected by the task reader" do
        assert Wire.normalize_task(@test_case["json"]) == nil
      end
    end

    for test_case <- @transport["recordVectors"] do
      @test_case test_case

      test "#{@test_case["id"]} survives both transport decoders and JSON encoding" do
        nats = normalize_record(@test_case["record"], @test_case["nats"])
        http = normalize_record(@test_case["record"], @test_case["http"])

        assert nats == http

        for field <- [
              "settlementSeq",
              "attempt",
              "attemptCount",
              "policyId",
              "failureClass",
              "nextRetryAt"
            ] do
          assert_optional_field(nats, @test_case["nats"], field)
          assert_optional_field(http, @test_case["http"], field)
        end

        encoded = nats |> Jason.encode!() |> Jason.decode!()

        for field <- [
              "settlementSeq",
              "attempt",
              "attemptCount",
              "policyId",
              "failureClass",
              "nextRetryAt"
            ] do
          if Map.has_key?(@test_case["nats"], field) do
            assert encoded[field] == @test_case["nats"][field]
          else
            refute Map.has_key?(encoded, field)
          end
        end
      end
    end
  end

  describe "wire_vectors.json retry decisions" do
    for test_case <- @wire["retryDecisionVectors"] do
      @test_case test_case

      test @test_case["id"] do
        expected = @test_case["engine"]["action"]

        actual =
          ConnectTransport.build_http_body_safe("task.release", "origin", @test_case["json"])

        case expected do
          "accept" ->
            assert {:ok, body} = actual
            assert body["id"] == @test_case["json"]["id"]
            assert body["version"] == @test_case["json"]["version"]
            assert body["retry"] == @test_case["json"]["retry"]

          "reject" ->
            assert {:error, _reason} = actual
        end
      end
    end
  end

  describe "transport_vectors.json request bodies" do
    for test_case <- @transport["cases"] do
      @test_case test_case

      test @test_case["id"] do
        actual =
          ConnectTransport.build_http_body(
            @test_case["kind"],
            @transport["origin"],
            @test_case["data"]
          )
          |> json_roundtrip()

        expected =
          Map.new(@test_case["httpBody"], fn {key, value} ->
            if key in ["timeoutAt", "param", "tags"] and value == nil do
              {key, default_for(key)}
            else
              {key, value}
            end
          end)

        assert actual == expected
      end
    end
  end

  describe "transport_vectors.json version request bodies" do
    for test_case <- @transport["versionTransportVectors"] do
      @test_case test_case

      test @test_case["id"] do
        actual =
          ConnectTransport.build_http_body(
            @test_case["kind"],
            @transport["origin"],
            @test_case["natsData"]
          )
          |> json_roundtrip()

        assert actual == @test_case["httpBody"]
      end
    end
  end

  describe "legacy fixture" do
    test "reads every legacy request and response" do
      for step <- @legacy["steps"] do
        request = step["request"]
        response = Wire.decode_response(step["response"])

        assert request["head"]["version"] == @legacy["version"]
        assert response.head.version == @legacy["version"]
        assert response.kind == step["response"]["kind"]
        assert response.head.status >= 200

        if is_map(response.data) do
          if Map.has_key?(response.data, "promise") do
            assert Wire.normalize_promise(response.data["promise"])
          end

          if Map.has_key?(response.data, "task") do
            assert Wire.normalize_task(response.data["task"])
          end

          if Map.has_key?(response.data, "schedule") do
            assert Wire.normalize_schedule(response.data["schedule"])
          end

          if Map.has_key?(response.data, "preload") do
            assert is_list(response.data["preload"])
          end
        end

        if step["step"] == 6, do: assert(response.head.status == 200)
        if step["step"] == 22, do: assert(response.head.status == 422)
      end
    end
  end

  defp normalize_record("promise", json), do: Wire.normalize_promise(json)
  defp normalize_record("task", json), do: Wire.normalize_task(json)

  defp assert_optional_value(record, field, nil) do
    refute Map.has_key?(record, String.to_atom(field))
  end

  defp assert_optional_value(record, "parked", value) do
    assert record |> Map.fetch!(:parked) |> json_roundtrip() == value
  end

  defp assert_optional_value(record, field, value) do
    assert Map.fetch!(record, String.to_atom(field)) == value
  end

  defp assert_optional_field(record, source, field) do
    key = String.to_atom(field)

    if Map.has_key?(source, field) do
      assert Map.fetch!(record, key) == source[field]
    else
      refute Map.has_key?(record, key)
    end
  end
end
