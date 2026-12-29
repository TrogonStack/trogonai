import type { CreateSchedule, ScheduleProjection } from '@trogonai/proto';

import type { ProjectId } from '@/features/projects/domain/project-id';

import type { SchedulerIdentity } from './http/wire';

export interface SchedulesClient {
  list(): Promise<readonly ScheduleProjection[]>;
  get(id: string): Promise<ScheduleProjection | undefined>;
  create(command: CreateSchedule): Promise<ScheduleProjection>;
  pause(id: string): Promise<void>;
  resume(id: string): Promise<void>;
  remove(id: string): Promise<void>;
}
/** The live scheduler behind the clients. */
export interface SchedulerService {
  /** Asked afresh each time, so a sign-in or sign-out shows at once. */
  whoAmI(): Promise<SchedulerIdentity>;
}
export interface SchedulesClients {
  forProject(id: ProjectId): SchedulesClient;
  /** Absent for the in-memory demo, which nothing arms or delivers. */
  readonly service?: SchedulerService;
}
