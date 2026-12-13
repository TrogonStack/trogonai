/**
 * @durable-nats/sdk: public API surface.
 */

export {
  FUNCTION_VERSION_MAX_LEN,
  MAX_WORKER_DECLARATION_PAIRS,
  RETRY_ACCOUNTING_CAPABILITY,
  RETRY_AFTER_MAX_MS,
  RETRY_FAILURE_CLASSES,
  RETRY_POLICY_ID_MAX_BYTES,
  SIGNAL_INBOX_CAPABILITY,
  VERSION,
  decodeRetryEnvelope,
  decodeTaskRetryDecision,
  decodeTaskRecord,
  validateFunctionVersion,
  validateWorkerDeclaration,
} from "./wire.js";
export type {
  Value,
  Tags,
  DurablePromise,
  Task,
  TaskRetryDecision,
  TaskRetryEnvelope,
  RetryFailureClass,
  Schedule,
  RequestHead,
  ResponseHead,
  RequestEnvelope,
  ResponseEnvelope,
  EngineInfo,
  PromiseCreateData,
  PromiseSettleData,
  PromiseRegisterListenerData,
  ExecuteMsg,
  TaskSuspendData,
  TaskCreateData,
  TaskCreateResponse,
  TaskHeartbeatResponseData,
  ScheduleCreateData,
  SignalReceipt,
  SignalReceiptState,
  SignalDelivery,
  SignalSendData,
  SignalSendResponseData,
  SignalReceiveData,
  SignalReceiveResponseData,
  SignalBindData,
  SignalBindResponseData,
  SignalReceiptData,
  SignalReceiptResponseData,
  SignalCloseData,
  SignalCloseResponseData,
  UnblockMsg,
  WorkerFunction,
  TaskParking,
  TaskParkingReason,
} from "./wire.js";
export { isPending, isSettled } from "./wire.js";

export { defaultCodec, JsonBase64Codec } from "./codec.js";
export type { Codec, Encryptor } from "./codec.js";

export {
  NatsNetwork,
  LocalNetwork,
  LocalClock,
  LocalUnsupportedOperationError,
  DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES,
  publishSubject,
  versionedQueueGroup,
  versionedWorkerSubject,
  workerSubject,
  newCorrId,
} from "./network.js";
export type {
  Network,
  NetworkOptions,
  NetworkRequestOptions,
  NetworkSubscribeOptions,
  NetworkStatus,
  LocalNetworkCapabilities,
  LocalNetworkOptions,
} from "./network.js";
export {
  ConnectNetwork,
  DEFAULT_HTTP_BODY_LIMIT_BYTES,
} from "./connectNetwork.js";

export {
  discoverEngine,
  defaultEngineDiscoveryRetry,
  ENGINE_INFO_KIND,
  ENGINE_INFO_CAPABILITY,
  ENGINE_INFO_SCOPE,
} from "./engineDiscovery.js";
export type {
  EngineDiscoveryOptions,
  EngineDiscoveryTransport,
} from "./engineDiscovery.js";

export { Client, WorkflowNamespace, Handle, PromiseNamespace } from "./client.js";
export type {
  ConnectOptions,
  LocalOptions,
  ResultWaitOptions,
  InspectOptions,
  RunOptions,
  WorkflowStartOptions,
} from "./client.js";

export {
  CANCEL_REASON_VERSION,
  CANCEL_SEND_ATTEMPTS,
  CancellationNamespace,
  RunCancellation,
  parseCancellationNotice,
  parseCancellationNotices,
  parseCancellationRecord,
} from "./cancellation.js";
export type {
  CancelCertainty,
  CancelChildSummary,
  CancelCleanup,
  CancelDetachedSummary,
  CancelEffect,
  CancelLease,
  CancelReason,
  CancelReconciliation,
  CancelRunOptions,
  CancelRunResult,
  CancelWorkerAck,
  CancellationNotice,
  CancellationObservation,
  CancellationReadResult,
  CancellationRecord,
  CancellationStage,
  CancellationWinner,
  CleanupHook,
  CleanupHookEffect,
  CleanupOutcome,
  ContextCancellation,
  ReconcileCancellationOptions,
  ReconcileOutcome,
} from "./cancellation.js";

export {
  inspectRetained,
  parseRunInspection,
  summarizePromise,
} from "./inspection.js";
export type {
  InspectionReasonKind,
  InspectionReasonAction,
  InspectionReasonAuthority,
  InspectionChildKind,
  InspectionReason,
  InspectionRoot,
  ObservedChild,
  ObservedTimer,
  ObservedWait,
  ObservedInflight,
  InspectionObservations,
  RunInspection,
  InspectionSource,
  InspectionBuildOptions,
} from "./inspection.js";

export { WaitNamespace, EXTERNAL_WAIT_TIMEOUT_AT } from "./waits.js";
export type { ExternalWaitOptions } from "./waits.js";

export { Worker } from "./worker.js";
export type {
  WorkerFn,
  WorkerOptions,
  WorkerStartOptions,
  LocalWorkerOptions,
  WorkerStopOptions,
  WorkerStopResult,
  WorkerReadiness,
  WorkerReadinessState,
  WorkerTransport,
  WorkerClosedReason,
} from "./worker.js";
export type {
  WorkerHandlerOutcome,
  WorkerOperationalEvent,
  WorkerOperationalEventObserver,
  WorkerOperationalEventsOption,
  WorkerOperationalEventStats,
  WorkerOwnershipLossReason,
  WorkerResumeKind,
} from "./operationalEvents.js";

export { Context } from "./context.js";
export type {
  ContextInfo,
  ContextCallOptions,
  GeneratorFn,
  AnyFn,
  RaceBranch,
  RaceBranchValue,
  TimedWaitOptions,
  SignalReceiveContextOptions,
} from "./context.js";

export { FunctionRegistry, RESERVED_PREFIX, NOW_NAME, RANDOM_NAME, UUID_NAME } from "./registry.js";
export type { RegisteredFn, RegisterOptions } from "./registry.js";

export {
  defineWorkflow,
  isWorkflowDefinition,
  validateWorkflowInput,
} from "./definition.js";
export type {
  AnyWorkflowDefinition,
  WorkflowDefinition,
  WorkflowDefinitionOptions,
  WorkflowDefinitionSettings,
  WorkflowHandler,
  WorkflowHandlerDefinitionOptions,
  WorkflowInputOf,
  WorkflowInputSchema,
  WorkflowInputValidator,
  WorkflowOutputOf,
  WorkflowResult,
} from "./definition.js";

export {
  Exponential,
  Constant,
  Never,
  classifyRetryFailure,
  defaultRetryPolicy,
  retryAfterMs,
  retryPolicyId,
} from "./retry.js";
export type { RetryAttemptScope, RetryPolicy } from "./retry.js";

export { ScheduleNamespace } from "./schedules.js";
export type { ScheduleCreateOptions } from "./schedules.js";

export { SignalNamespace } from "./signals.js";
export type {
  SignalSendOptions,
  SignalReceiveOptions,
  SignalBindOptions,
  SignalReceiptOptions,
  SignalCloseOptions,
  SignalSendResult,
  SignalMessage,
  SignalReceiveResult,
  SignalBindResult,
  SignalReceiptResult,
  SignalCloseResult,
} from "./signals.js";

export type {
  Effect,
  RaceEffect,
  RaceBranchEffect,
  RaceResult,
  TimedWaitResult,
  RunEffect,
  RpcEffect,
  SleepEffect,
  DetachedEffect,
  VersionEffect,
  RecordedEffect,
  SignalBindEffect,
  SignalReceiveEffect,
  CoroutineResult,
} from "./coroutine.js";
export {
  runCoroutine,
  sendTaskSuspend,
  PendingHandle,
  SETTLEMENT_SEQUENCE_CAPABILITY,
} from "./coroutine.js";

export {
  NondeterminismError,
  InterruptedError,
  PayloadTooLargeError,
  TransientError,
  InfrastructureError,
  NetworkError,
  ResultWaitTimeoutError,
  UnrecognizedReplyError,
  EngineDiscoveryError,
  EngineIncompatibleError,
  EngineUnavailableError,
  JournalLoadError,
  InflightMarkerError,
  LeaseLostError,
  VersionMismatchError,
  RetryPolicyConfigurationError,
  RetryPolicyMismatchError,
  VersionMarkerError,
  ValueDecodeError,
  WorkflowInputValidationError,
  INVALID_INPUT,
  invalidInputFailureValue,
  PAYLOAD_TOO_LARGE_CODE,
  describeIdentity,
  identityOf,
  RETRY_POLICY_MISMATCH_CODE,
  isRetryPolicyMismatch,
  isVersionMismatch,
  VERSION_MISMATCH_CODE,
  retryPolicyMismatchIds,
  retryPolicyMismatchValue,
  SIGNAL_ERROR_CODES,
  signalErrorCode,
  signalErrorCodeFromMessage,
  CANCEL_ERROR_CODES,
  CANCEL_NOT_FOUND_CODE,
  CANCEL_UNSUPPORTED_REASON_VERSION_CODE,
  CANCEL_ID_CONFLICT_CODE,
  CANCEL_NOT_ACQUIRED_CODE,
  CANCEL_LEASE_HOLDER_MISMATCH_CODE,
  CANCEL_ACK_CONFLICT_CODE,
  CANCEL_RECONCILE_CONFLICT_CODE,
  CANCEL_PARENT_CANCELED_CODE,
  CancellationError,
  CancellationNotFoundError,
  UnsupportedReasonVersionError,
  CancelIdConflictError,
  CancellationNotAcquiredError,
  LeaseHolderMismatchError,
  AckConflictError,
  ReconcileConflictError,
  ParentCanceledError,
  RunCanceledError,
  CleanupHookAlreadyRegisteredError,
  cancellationErrorCode,
  mapCancellationError,
} from "./errors.js";
export type {
  CallIdentity,
  PayloadLimitKind,
  PayloadTooLargeOptions,
  EngineIncompatibleOptions,
  EngineUnavailableOptions,
  UnrecognizedReplyOptions,
  UnrecognizedReplyReason,
  SignalErrorCode,
  CancelErrorCode,
  CancellationErrorOptions,
} from "./errors.js";

export { replay } from "./replay.js";
export { replayPending, isRootRun } from "./replayPending.js";
export type { ReplayPendingOptions, ReplayPendingSummary, OutcomeCounts } from "./replayPending.js";
export type {
  ReplayOptions,
  ReplayReport,
  ReplayOutcome,
  ReplayCall,
  ReplayCallKind,
  StoredOutcome,
} from "./replay.js";
