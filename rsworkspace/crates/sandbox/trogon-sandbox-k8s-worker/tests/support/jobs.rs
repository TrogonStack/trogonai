use super::*;

impl State {
    pub(super) fn insert_job(&mut self, job: Value) -> Value {
        self.jobs_created += 1;
        let created = self.insert("jobs", job);
        if created["spec"]["suspend"] != true {
            self.start_job_pod(&created);
        }
        let mut reply = created;
        if self.omit_job_uid
            && let Some(metadata) = reply["metadata"].as_object_mut()
        {
            metadata.remove("uid");
        }
        reply
    }

    pub(super) fn start_job_pod(&mut self, created: &Value) {
        let name = created["metadata"]["name"].as_str().unwrap_or_default().to_string();
        let phase = self.pod_phase.clone().unwrap_or_else(|| "Running".into());
        let ready = phase == "Running";
        let pod = json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": format!("{name}-pod"),
                "labels": {"job-name": name},
                "ownerReferences": [{"apiVersion": "batch/v1", "kind": "Job", "name": name,
                    "uid": created["metadata"]["uid"], "controller": true}]},
            "spec": {"containers": [{"name": "agent", "image": IMAGE}]},
            "status": {"phase": phase, "containerStatuses": [{"name": "agent", "ready": ready,
                "restartCount": 0, "image": IMAGE, "imageID": "fixture-image",
                "state": {"running": {}}}]}
        });
        self.insert("pods", pod);
    }
}
