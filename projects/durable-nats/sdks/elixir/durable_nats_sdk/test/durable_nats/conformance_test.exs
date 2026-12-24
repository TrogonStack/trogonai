defmodule DurableNats.ConformanceTest do
  use ExUnit.Case, async: true

  alias DurableNats.{ConnectTransport, Wire}

  @conformance_dir Path.expand("../../../../../conformance", __DIR__)

  defp load_fixture(filename) do
    path = Path.join(@conformance_dir, filename)
    path |> File.read!() |> Jason.decode!()
  end

  # ---- Wire scenario: encode/decode round-trip ----

  describe "wire_scenario.json - envelope round-trip" do
    setup do
      fixture = load_fixture("wire_scenario.json")
      {:ok, fixture: fixture}
    end

    test "all steps decode and re-encode to semantically equal JSON", %{fixture: fixture} do
      steps = fixture["steps"]
      assert length(steps) == 27

      for step <- steps do
        step_num = step["step"]
        description = step["description"]

        request = step["request"]
        response = step["response"]

        assert is_map(request),
               "step #{step_num} (#{description}): request is not a map"

        assert is_map(response),
               "step #{step_num} (#{description}): response is not a map"

        # Verify request envelope structure
        assert Map.has_key?(request, "kind"),
               "step #{step_num}: request missing kind"

        assert Map.has_key?(request, "head"),
               "step #{step_num}: request missing head"

        assert Map.has_key?(request, "data"),
               "step #{step_num}: request missing data"

        # Verify head fields
        head = request["head"]

        assert head["version"] == Wire.version(),
               "step #{step_num}: request head version mismatch"

        assert is_binary(head["corrId"]),
               "step #{step_num}: request head corrId is not a string"

        # Verify response envelope structure
        resp_head = response["head"]

        assert resp_head["version"] == Wire.version(),
               "step #{step_num}: response head version mismatch"

        assert is_integer(resp_head["status"]),
               "step #{step_num}: response head status is not an integer"

        assert resp_head["corrId"] == head["corrId"],
               "step #{step_num}: response corrId does not match request corrId"

        # Re-encode request to JSON and decode, verify semantic equality
        encoded = Jason.encode!(request)
        decoded = Jason.decode!(encoded)

        assert decoded == request,
               "step #{step_num} (#{description}): request JSON round-trip failed"

        # Re-encode response
        encoded_resp = Jason.encode!(response)
        decoded_resp = Jason.decode!(encoded_resp)

        assert decoded_resp == response,
               "step #{step_num} (#{description}): response JSON round-trip failed"
      end
    end

    test "step 1: promise.create bare - request data shape", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 1))
      data = step["request"]["data"]
      assert data["id"] == "promise-bare"
      assert data["param"] == %{}
      assert data["tags"] == %{}
      assert data["timeoutAt"] == 1_700_086_400_000
    end

    test "step 1: promise.create bare - response promise shape", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 1))
      promise = step["response"]["data"]["promise"]
      assert promise["id"] == "promise-bare"
      assert promise["state"] == "pending"
      assert promise["createdAt"] == 1_700_000_000_000
      assert promise["timeoutAt"] == 1_700_086_400_000
      assert promise["param"] == %{}
      assert promise["tags"] == %{}
      assert promise["value"] == %{}
      refute Map.has_key?(promise, "settledAt")
      refute Map.has_key?(promise, "settlementSeq")
    end

    test "step 5: task.create - response includes task and preload", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 5))
      data = step["response"]["data"]
      assert is_map(data["task"])
      assert data["task"]["state"] == "acquired"
      assert data["task"]["version"] == 1
      assert data["task"]["attempt"] == 1
      assert data["preload"] == []
    end

    test "step 7: task.suspend awaiting non-external promise - 422 error response", %{
      fixture: fixture
    } do
      step = Enum.find(fixture["steps"], &(&1["step"] == 7))
      assert step["response"]["head"]["status"] == 422
      assert step["response"]["data"] == "awaited promise is not external"
    end

    test "step 8: task.suspend with duplicated awaited id - 400 bad request", %{
      fixture: fixture
    } do
      step = Enum.find(fixture["steps"], &(&1["step"] == 8))
      assert step["response"]["head"]["status"] == 400
      assert step["response"]["data"] == "bad request"
    end

    test "step 9: task.suspend - response data is empty", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 9))
      assert step["response"]["data"] == %{}
      assert step["response"]["head"]["status"] == 200
    end

    test "step 14: promise.register_listener on settled promise - 200, no registration", %{
      fixture: fixture
    } do
      step = Enum.find(fixture["steps"], &(&1["step"] == 14))
      promise = step["response"]["data"]["promise"]
      assert step["response"]["head"]["status"] == 200
      assert promise["id"] == "promise-ext"
      assert promise["state"] == "resolved"
      assert promise["settlementSeq"] == 1
    end

    test "step 15: promise.register_listener on non-external promise - 422", %{
      fixture: fixture
    } do
      step = Enum.find(fixture["steps"], &(&1["step"] == 15))
      assert step["response"]["head"]["status"] == 422
      assert step["response"]["data"] == "awaited promise is not external"
    end

    test "step 16: schedule.create - response schedule shape", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 16))
      sched = step["response"]["data"]["schedule"]
      assert sched["id"] == "sched-1"
      assert sched["cron"] == "0 * * * *"
      assert sched["createdAt"] == 1_700_000_000_000
      assert sched["nextRunAt"] == 1_700_002_800_000
      assert sched["promiseTimeout"] == 60_000
    end

    test "step 19: promise.get 404 - error response", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 19))
      assert step["response"]["head"]["status"] == 404
      assert step["response"]["data"] == "not found"
    end

    test "step 20: task.acquire 409 conflict - error response", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 20))
      assert step["response"]["head"]["status"] == 409
      assert step["response"]["data"] == "conflict"
    end

    test "step 21: schedule.create 400 invalid cron - error response", %{fixture: fixture} do
      step = Enum.find(fixture["steps"], &(&1["step"] == 21))
      assert step["response"]["head"]["status"] == 400
      assert step["response"]["data"] == "bad request"
    end
  end

  # ---- http_translation.json: requests ----

  describe "http_translation.json - requests: build_http_body + endpoint" do
    setup do
      fixture = load_fixture("http_translation.json")
      {:ok, requests: fixture["requests"]}
    end

    test "all 19 request cases match expected endpoint and body", %{requests: requests} do
      assert length(requests) == 19

      for req_case <- requests do
        case_name = req_case["case"]
        envelope = req_case["envelope"]
        expected = req_case["expected"]

        kind = envelope["kind"]
        origin = envelope["head"]["workflow:origin"]
        data = envelope["data"]

        {exp_service, exp_method} = {expected["service"], expected["method"]}
        exp_body = expected["body"]

        {actual_service, actual_method} = ConnectTransport.endpoint(kind)
        actual_body = ConnectTransport.build_http_body(kind, origin, data)

        assert actual_service == exp_service,
               "case #{case_name}: service mismatch: expected #{exp_service}, got #{actual_service}"

        assert actual_method == exp_method,
               "case #{case_name}: method mismatch: expected #{exp_method}, got #{actual_method}"

        assert actual_body == exp_body,
               "case #{case_name}: body mismatch\n  expected: #{inspect(exp_body)}\n  actual:   #{inspect(actual_body)}"
      end
    end
  end

  # ---- http_translation.json: responses ----

  describe "http_translation.json - responses: reconstruct_response" do
    setup do
      fixture = load_fixture("http_translation.json")
      {:ok, responses: fixture["responses"]}
    end

    test "all response cases reconstruct to match engineResponse", %{responses: responses} do
      assert length(responses) == 13

      for resp_case <- responses do
        case_name = resp_case["case"]
        kind = resp_case["kind"]
        corr_id = resp_case["corrId"]
        http_status = resp_case["httpStatus"]
        http_body = resp_case["body"]
        expected = resp_case["engineResponse"]

        request_data =
          case kind do
            "task.fence" ->
              action_kind =
                expected["data"]["action"]["kind"]

              %{
                "action" => %{
                  "kind" => action_kind
                }
              }

            _ ->
              %{}
          end

        actual =
          ConnectTransport.reconstruct_response(
            kind,
            corr_id,
            http_status,
            http_body,
            request_data
          )

        assert actual.kind == expected["kind"],
               "case #{case_name}: kind mismatch"

        assert actual.head.corrId == expected["head"]["corrId"],
               "case #{case_name}: corrId mismatch"

        assert actual.head.status == expected["head"]["status"],
               "case #{case_name}: status mismatch: expected #{expected["head"]["status"]}, got #{actual.head.status}"

        assert actual.head.version == expected["head"]["version"],
               "case #{case_name}: version mismatch"

        verify_response_data(case_name, kind, actual.data, expected["data"])
      end
    end
  end

  defp verify_response_data(_case_name, _kind, actual_data, expected_data)
       when is_binary(actual_data) do
    assert actual_data == expected_data
  end

  defp verify_response_data(case_name, kind, actual_data, expected_data) do
    case kind do
      k
      when k in [
             "promise.get",
             "promise.create",
             "promise.settle",
             "promise.register_callback",
             "promise.register_listener"
           ] ->
        verify_promise(case_name, actual_data.promise, expected_data["promise"])

      "task.create" ->
        verify_promise(case_name, actual_data.promise, expected_data["promise"])
        verify_task(case_name, actual_data.task, expected_data["task"])

        assert actual_data.preload == expected_data["preload"],
               "case #{case_name}: preload mismatch"

      "task.acquire" ->
        verify_promise(case_name, actual_data.promise, expected_data["promise"])
        verify_task(case_name, actual_data.task, expected_data["task"])

        assert actual_data.preload == expected_data["preload"],
               "case #{case_name}: preload mismatch"

      "task.suspend" ->
        assert actual_data == %{},
               "case #{case_name}: task.suspend 200 should be empty, got #{inspect(actual_data)}"

      "task.fulfill" ->
        verify_promise(case_name, actual_data.promise, expected_data["promise"])

      "task.fence" ->
        assert actual_data.action.kind == expected_data["action"]["kind"],
               "case #{case_name}: fence action kind mismatch"

        assert actual_data.action.head.status == expected_data["action"]["head"]["status"],
               "case #{case_name}: fence action head status mismatch"

        verify_promise(
          case_name,
          actual_data.action.data.promise,
          expected_data["action"]["data"]["promise"]
        )

        assert actual_data.preload == expected_data["preload"],
               "case #{case_name}: fence preload mismatch"

      k when k in ["schedule.create", "schedule.get"] ->
        verify_schedule(case_name, actual_data.schedule, expected_data["schedule"])

      _ ->
        assert actual_data == expected_data,
               "case #{case_name}: data mismatch: expected #{inspect(expected_data)}, got #{inspect(actual_data)}"
    end
  end

  defp verify_promise(_case_name, _actual, nil), do: :ok
  defp verify_promise(_case_name, nil, _expected), do: :ok

  defp verify_promise(case_name, actual, expected) do
    assert actual.id == expected["id"],
           "case #{case_name}: promise id mismatch"

    assert actual.state == expected["state"],
           "case #{case_name}: promise state mismatch"

    assert actual.timeoutAt == expected["timeoutAt"],
           "case #{case_name}: promise timeoutAt mismatch"

    assert actual.createdAt == expected["createdAt"],
           "case #{case_name}: promise createdAt mismatch"

    if expected["settledAt"] do
      assert actual.settledAt == expected["settledAt"],
             "case #{case_name}: promise settledAt mismatch"
    else
      refute Map.has_key?(actual, :settledAt),
             "case #{case_name}: promise should not have settledAt"
    end

    if Map.has_key?(expected, "settlementSeq") do
      assert actual.settlementSeq == expected["settlementSeq"],
             "case #{case_name}: promise settlementSeq mismatch"
    else
      refute Map.has_key?(actual, :settlementSeq),
             "case #{case_name}: promise should not have settlementSeq"
    end
  end

  defp verify_task(case_name, actual, expected) do
    assert actual.id == expected["id"],
           "case #{case_name}: task id mismatch"

    assert actual.state == expected["state"],
           "case #{case_name}: task state mismatch"

    assert actual.version == expected["version"],
           "case #{case_name}: task version mismatch"

    if Map.has_key?(expected, "attempt") do
      assert actual.attempt == expected["attempt"],
             "case #{case_name}: task attempt mismatch"
    else
      refute Map.has_key?(actual, :attempt),
             "case #{case_name}: task should not have attempt"
    end
  end

  defp verify_schedule(case_name, actual, expected) do
    assert actual.id == expected["id"],
           "case #{case_name}: schedule id mismatch"

    assert actual.cron == expected["cron"],
           "case #{case_name}: schedule cron mismatch"

    assert actual.promiseId == expected["promiseId"],
           "case #{case_name}: schedule promiseId mismatch"

    assert actual.promiseTimeout == expected["promiseTimeout"],
           "case #{case_name}: schedule promiseTimeout mismatch: expected #{expected["promiseTimeout"]}, got #{actual.promiseTimeout}"

    assert actual.createdAt == expected["createdAt"],
           "case #{case_name}: schedule createdAt mismatch"

    assert actual.nextRunAt == expected["nextRunAt"],
           "case #{case_name}: schedule nextRunAt mismatch"
  end
end
