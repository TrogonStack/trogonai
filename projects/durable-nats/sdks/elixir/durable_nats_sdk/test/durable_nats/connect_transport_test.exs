defmodule DurableNats.ConnectTransportTest do
  use ExUnit.Case, async: true

  alias DurableNats.ConnectTransport

  describe "endpoint/1" do
    test "known kinds return {service, method}" do
      assert ConnectTransport.endpoint("promise.get") == {"PromiseService", "Get"}
      assert ConnectTransport.endpoint("promise.create") == {"PromiseService", "Create"}
      assert ConnectTransport.endpoint("promise.settle") == {"PromiseService", "Settle"}

      assert ConnectTransport.endpoint("promise.register_callback") ==
               {"PromiseService", "RegisterCallback"}

      assert ConnectTransport.endpoint("promise.register_listener") ==
               {"PromiseService", "RegisterListener"}

      assert ConnectTransport.endpoint("task.get") == {"TaskService", "Get"}
      assert ConnectTransport.endpoint("task.create") == {"TaskService", "Create"}
      assert ConnectTransport.endpoint("task.acquire") == {"TaskService", "Acquire"}
      assert ConnectTransport.endpoint("task.release") == {"TaskService", "Release"}
      assert ConnectTransport.endpoint("task.heartbeat") == {"TaskService", "Heartbeat"}
      assert ConnectTransport.endpoint("task.fulfill") == {"TaskService", "Fulfill"}
      assert ConnectTransport.endpoint("task.suspend") == {"TaskService", "Suspend"}
      assert ConnectTransport.endpoint("task.fence") == {"TaskService", "Fence"}
      assert ConnectTransport.endpoint("task.halt") == {"TaskService", "Halt"}
      assert ConnectTransport.endpoint("task.continue") == {"TaskService", "Continue"}
      assert ConnectTransport.endpoint("worker.announce") == {"WorkerService", "Announce"}
      assert ConnectTransport.endpoint("schedule.get") == {"ScheduleService", "Get"}
      assert ConnectTransport.endpoint("schedule.create") == {"ScheduleService", "Create"}
      assert ConnectTransport.endpoint("schedule.delete") == {"ScheduleService", "Delete"}
    end

    test "object kinds map to the ObjectService RPCs" do
      assert ConnectTransport.endpoint("object.invoke") == {"ObjectService", "InvokeObject"}
      assert ConnectTransport.endpoint("object.get") == {"ObjectService", "GetObject"}
      assert ConnectTransport.endpoint("object.commit") == {"ObjectService", "CommitObject"}
      assert ConnectTransport.endpoint("object.turn") == {"ObjectService", "TurnObject"}

      assert ConnectTransport.endpoint("object.turn.commit") ==
               {"ObjectService", "CommitObjectTurn"}
    end

    test "unknown kind returns nil" do
      assert ConnectTransport.endpoint("debug.ping") == nil
      assert ConnectTransport.endpoint("unknown") == nil
    end

    test "cancellation and heartbeat notice kinds have Connect endpoints" do
      assert ConnectTransport.endpoint("cancel.request") == {"CancelService", "Request"}
      assert ConnectTransport.endpoint("cancel.get") == {"CancelService", "Get"}
      assert ConnectTransport.endpoint("cancel.ack") == {"CancelService", "Ack"}
      assert ConnectTransport.endpoint("cancel.reconcile") == {"CancelService", "Reconcile"}

      resp =
        ConnectTransport.reconstruct_response("task.heartbeat", "c1", 200, %{
          "cancellations" => [
            %{"id" => "run", "cancelId" => "cancel-1", "stage" => "worker_observed"}
          ]
        })

      assert [notice] = resp.data.cancellations
      assert notice["id"] == "run"
    end

    test "compensation kinds have Connect endpoints and normalized records" do
      assert ConnectTransport.endpoint("compensation.begin") ==
               {"CompensationService", "Begin"}

      assert ConnectTransport.endpoint("compensation.action_report") ==
               {"CompensationService", "ReportAction"}

      assert ConnectTransport.endpoint("compensation.intervention_open") ==
               {"CompensationService", "OpenIntervention"}

      assert ConnectTransport.endpoint("compensation.resolve") ==
               {"CompensationService", "Resolve"}

      assert ConnectTransport.endpoint("compensation.get") ==
               {"CompensationService", "Get"}

      response =
        ConnectTransport.reconstruct_response("compensation.begin", "c1", 200, %{
          "compensation" => %{
            "version" => 1,
            "id" => "run-1",
            "phase" => "needs_intervention",
            "originalFailure" => %{"value" => %{}},
            "actions" => [],
            "interventions" => [
              %{
                "actionId" => "release",
                "failure" => %{"value" => %{}},
                "allowedResolutions" => ["mark_completed"],
                "status" => "open",
                "openedAt" => "1700000000001",
                "intentDigest" => "digest"
              }
            ],
            "intentDigest" => "record",
            "createdAt" => "1700000000000",
            "updatedAt" => "1700000000001",
            "rootState" => "pending"
          },
          "promise" => %{
            "id" => "run-1",
            "state" => "pending",
            "param" => %{},
            "value" => %{},
            "tags" => %{},
            "timeoutAt" => 1,
            "createdAt" => 1
          },
          "created" => true
        })

      assert response.data.created == true
      assert response.data.compensation.created_at == 1_700_000_000_000
      assert hd(response.data.compensation.interventions).opened_at == 1_700_000_000_001
    end
  end

  describe "reconstruct_response/5 - error mapping" do
    test "maps invalid_argument to 400" do
      resp =
        ConnectTransport.reconstruct_response("promise.get", "c1", 400, %{
          "code" => "invalid_argument",
          "message" => "bad input"
        })

      assert resp.head.status == 400
      assert resp.data == "bad input"
    end

    test "maps not_found to 404" do
      resp =
        ConnectTransport.reconstruct_response("promise.get", "c1", 404, %{
          "code" => "not_found",
          "message" => "not found"
        })

      assert resp.head.status == 404
      assert resp.data == "not found"
    end

    test "maps already_exists to 409" do
      resp =
        ConnectTransport.reconstruct_response("task.acquire", "c1", 409, %{
          "code" => "already_exists",
          "message" => "conflict"
        })

      assert resp.head.status == 409
    end

    test "keeps a structured reason for a task version-mismatch refusal" do
      resp =
        ConnectTransport.reconstruct_response("task.acquire", "c1", 409, %{
          "code" => "already_exists",
          "message" =>
            "task.acquire failed: version_mismatch: worker does not serve the recorded function version"
        })

      assert resp.head.status == 409
      assert resp.data["code"] == "version_mismatch"
      assert resp.data["reason"] == "version_mismatch"
    end

    test "leaves a task conflict without an engine code as the message" do
      resp =
        ConnectTransport.reconstruct_response("task.acquire", "c1", 409, %{
          "code" => "already_exists",
          "message" => "conflict"
        })

      assert resp.head.status == 409
      assert resp.data == "conflict"
    end

    test "restores 410 only for a typed Gone detail on failed_precondition" do
      detail = %{"type" => "durable_nats.v1.GoneErrorDetail", "value" => ""}
      body = %{"code" => "failed_precondition", "message" => "opaque", "details" => [detail]}
      resp = ConnectTransport.reconstruct_response("promise.get", "c1", 400, body)
      assert resp.head.status == 410
      assert resp.data == "opaque"

      malformed = %{body | "details" => [%{detail | "value" => "bad"}]}

      assert ConnectTransport.reconstruct_response("promise.get", "c1", 400, malformed).head.status ==
               422
    end

    test "maps failed_precondition to 422" do
      resp =
        ConnectTransport.reconstruct_response("promise.create", "c1", 422, %{
          "code" => "failed_precondition",
          "message" => "precondition"
        })

      assert resp.head.status == 422
    end

    test "maps permission_denied to 403" do
      resp =
        ConnectTransport.reconstruct_response("promise.create", "c1", 403, %{
          "code" => "permission_denied",
          "message" => "denied"
        })

      assert resp.head.status == 403
    end

    test "maps unimplemented to 501" do
      resp =
        ConnectTransport.reconstruct_response("task.fence", "c1", 501, %{
          "code" => "unimplemented",
          "message" => "not impl"
        })

      assert resp.head.status == 501
    end

    test "maps unavailable to 503" do
      resp =
        ConnectTransport.reconstruct_response("promise.get", "c1", 503, %{
          "code" => "unavailable",
          "message" => "down"
        })

      assert resp.head.status == 503
    end

    test "unknown error code maps to 500" do
      resp =
        ConnectTransport.reconstruct_response("promise.get", "c1", 500, %{
          "code" => "unknown_code",
          "message" => "something"
        })

      assert resp.head.status == 500
    end

    test "carries Connect error message as data" do
      resp =
        ConnectTransport.reconstruct_response("promise.get", "c1", 404, %{
          "code" => "not_found",
          "message" => "not found"
        })

      assert resp.data == "not found"
    end
  end

  describe "reconstruct_response/5 - task.suspend 200 (registered callback)" do
    test "200 returns empty data" do
      body = %{"status" => 200}
      resp = ConnectTransport.reconstruct_response("task.suspend", "c4", 200, body)
      assert resp.head.status == 200
      assert resp.data == %{}
    end

    test "300 returns preload list" do
      body = %{"status" => 300, "preload" => []}
      resp = ConnectTransport.reconstruct_response("task.suspend", "c4", 200, body)
      assert resp.head.status == 300
      assert resp.data == %{preload: []}
    end
  end

  describe "build_http_body_safe/3" do
    test "rejects malformed string-form suspend actions" do
      assert {:error, %Jason.DecodeError{}} =
               ConnectTransport.build_http_body_safe("task.suspend", "g", %{
                 "id" => "t",
                 "version" => 1,
                 "actions" => ["not-json"]
               })
    end
  end

  describe "reconstruct_response/5 - task.fence" do
    test "promise.create action reconstructed correctly" do
      engine_response = %{
        "action" => %{
          "data" => %{
            "promise" => %{
              "createdAt" => 1_700_000_000_000,
              "id" => "child-promise-1",
              "param" => %{},
              "state" => "pending",
              "tags" => %{},
              "timeoutAt" => 1_700_086_400_000,
              "value" => %{}
            }
          },
          "head" => %{
            "corrId" => "ht-c13",
            "status" => 200,
            "version" => "2026-04-01"
          },
          "kind" => "promise.create"
        },
        "preload" => []
      }

      http_body = %{
        "actionPromise" => %{
          "createdAt" => "1700000000000",
          "id" => "child-promise-1",
          "param" => %{},
          "state" => "pending",
          "timeoutAt" => "1700086400000",
          "value" => %{}
        },
        "actionStatus" => 200,
        "status" => 200
      }

      request_data = %{
        "action" => %{
          "kind" => "promise.create",
          "data" => %{
            "id" => "child-promise-1",
            "param" => %{},
            "tags" => %{},
            "timeoutAt" => 1_700_086_400_000
          }
        },
        "id" => "task-x",
        "version" => 2
      }

      resp =
        ConnectTransport.reconstruct_response(
          "task.fence",
          "ht-c13",
          200,
          http_body,
          request_data
        )

      assert resp.head.status == 200
      assert resp.data.action.kind == "promise.create"
      assert resp.data.action.head.status == 200
      assert resp.data.action.data.promise.id == "child-promise-1"
      assert resp.data.action.data.promise.state == "pending"
      assert resp.data.action.data.promise.createdAt == 1_700_000_000_000
      assert resp.data.preload == []

      # Verify the engine response shape matches
      engine_resp =
        ConnectTransport.reconstruct_response(
          "task.fence",
          "ht-c13",
          200,
          http_body,
          request_data
        )

      action = engine_resp.data.action
      assert action.kind == engine_response["action"]["kind"]
      assert action.data.promise.id == engine_response["action"]["data"]["promise"]["id"]
    end
  end

  describe "reconstruct_response/5 - schedule.create" do
    test "defaults promiseTags to empty map when absent from HTTP body" do
      http_body = %{
        "schedule" => %{
          "createdAt" => "1700000000000",
          "cron" => "0 * * * *",
          "id" => "ht-sched-1",
          "nextRunAt" => "1700002800000",
          "promiseId" => "ht-sched-p-{{.id}}",
          "promiseParam" => %{},
          "promiseTimeout" => "60000"
        },
        "status" => 200
      }

      resp = ConnectTransport.reconstruct_response("schedule.create", "c9", 200, http_body)
      assert resp.data.schedule.promiseTags == %{}
      assert resp.data.schedule.promiseTimeout == 60_000
      assert resp.data.schedule.createdAt == 1_700_000_000_000
      assert resp.data.schedule.nextRunAt == 1_700_002_800_000
    end
  end

  describe "promise.search" do
    test "builds the body from state, tags, limit and cursor" do
      assert ConnectTransport.endpoint("promise.search") == {"PromiseService", "Search"}

      body =
        ConnectTransport.build_http_body("promise.search", "g", %{
          "state" => "pending",
          "tags" => %{"workflow:fn" => "wf"},
          "limit" => 2
        })

      assert body == %{
               "origin" => "g",
               "state" => "pending",
               "tags" => %{"workflow:fn" => "wf"},
               "limit" => 2
             }
    end

    test "reconstructs promises and the cursor" do
      resp =
        ConnectTransport.reconstruct_response("promise.search", "c1", 200, %{
          "promises" => [%{"id" => "a", "state" => "pending"}],
          "cursor" => "a"
        })

      assert %{promises: [%{id: "a"}], cursor: "a"} = resp.data

      resp = ConnectTransport.reconstruct_response("promise.search", "c1", 200, %{})
      assert resp.data == %{promises: []}
    end
  end
end
