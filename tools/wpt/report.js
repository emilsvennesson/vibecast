// WPT owns test registration, assertions, completion and status codes.
globalThis.wptReport = {ok: false, complete: false, passed: 0, failures: []};
add_result_callback(t => {
  if (t.status === t.PASS) wptReport.passed++;
  else wptReport.failures.push({name:t.name, status:t.status, message:t.message});
});
add_completion_callback((tests, status) => {
  wptReport.complete = true;
  wptReport.ok = status.status === status.OK && tests.length > 0 && wptReport.passed === tests.length;
  if (status.status !== status.OK) wptReport.error = status.message || status.status;
});
