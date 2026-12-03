-- source issues created
SELECT 'activity',json_array('created',s.id),s.id,'issues',
    $now,1,
    json_object('type','created','issue',s.id,'parent',s.parent_issue_id)
FROM issues s
WHERE $row;

-- source tasks task
SELECT 'activity',json_array('task',s.id),s.issue_id,'tasks',
    $now,1,
    json_object('type','task','task',s.id,'category',s.category,'previous_task',s.previous_task_id)
FROM tasks s
WHERE $row;

-- source runner_assignments assignment
SELECT 'activity',json_array('assignment',s.id),t.issue_id,'runner_assignments',
    $now,1,
    json_object('type','assignment','assignment',s.id,'task',s.task_id,'runner',s.runner_id,'agent',s.contract->'placement'->'agent'->>'id')
FROM runner_assignments s
JOIN tasks t ON t.id=s.task_id
WHERE $row;

-- source runner_assignments assignment_result state
SELECT 'activity',json_array('assignment_result',s.id,s.state),t.issue_id,'runner_assignments',
    $now,1,
    json_object('type','assignment_result','assignment',s.id,'task',s.task_id,'state',s.state,'agent',s.contract->'placement'->'agent'->>'id')
FROM runner_assignments s
JOIN tasks t ON t.id=s.task_id
WHERE $row AND s.state IN ('issued','rejected','revoked','expired');

-- source runner_assignments legacy_takeover history
SELECT 'activity',json_array('accepted',s.id),t.issue_id,'runner_assignments',NULL,1,
    json_object('type','assignment_result','assignment',s.id,'task',s.task_id,'state',s.state,'agent',s.contract->'placement'->'agent'->>'id')
FROM runner_assignments s JOIN tasks t ON t.id=s.task_id
WHERE $row AND s.state='accepted' AND NOT EXISTS(SELECT 1 FROM issue_messages m WHERE m.assignment_id=s.id AND m.kind='takeover');

-- source issue_activity transition
SELECT 'activity',json_array('transition',s.seq),s.issue_id,'issue_activity',
    s.changed_at*1000,1,
    json_object('type','transition','task',s.task_id,'previous',s.previous,'state',s.current,'record',s.seq)
FROM issue_activity s
WHERE $row;

-- source issue_transitions state_request
SELECT 'activity',json_array('state_request',s.id),s.issue_id,'issue_transitions',
    $now,1,
    json_object('type','state_request','operation',s.id,'actor',CASE WHEN op.id IS NULL THEN '用户接口' ELSE 'Owner' END,'state',s.state,'reason',s.reason)
FROM issue_transitions s
LEFT JOIN runner_operations op ON op.id=s.id
WHERE $row;

-- source task_controls stop_request
SELECT 'activity',json_array('stop_request',s.id),t.issue_id,'task_controls',
    $now,1,
    json_object('type','stop_request','control',s.id,'run',s.run_id,'task',s.task_id)
FROM task_controls s
JOIN tasks t ON t.id=s.task_id
WHERE $row AND s.action->>'kind'='stop';

-- source task_controls control_result state
SELECT 'activity',json_array('control_result',s.id,s.state),t.issue_id,'task_controls',
    $now,1,
    json_object('type','control_result','control',s.id,'state',s.state,'run',s.run_id,'task',s.task_id)
FROM task_controls s
JOIN tasks t ON t.id=s.task_id
WHERE $row AND s.action->>'kind'='stop' AND s.state!='pending';

-- source runner_run_events run_stop
SELECT 'input',json_array('stopped',s.observation->>'run_id'),t.issue_id,'runner_run_events',
    $now,1,
    json_object('type','run_stop','run',s.observation->>'run_id','task',t.id,'assignment',s.observation->>'assignment_id','outcome',s.observation->'phase'->>'outcome','thread',CASE WHEN s.observation->>'thread_id' IS NULL THEN '无原生线程记录' END,
        'reason',CASE WHEN s.observation->'phase'->>'error' LIKE '%git fetch failed%' THEN 'git fetch 失败' WHEN s.observation->'phase'->>'error' LIKE '%prepare Tend workspace%' THEN '准备工作区失败' WHEN s.observation->'phase'->>'error' IS NOT NULL THEN 'Runner 报告执行错误' END,'record',s.id)
FROM runner_run_events s
JOIN tasks t ON t.id=s.observation->>'task_id'
WHERE $row AND s.observation->'phase'->>'state'='stopped';

-- source runner_run_events received
SELECT 'activity',json_array('received',p.id,s.observation->>'run_id'),t.issue_id,'runner_run_events',
    coalesce(s.observation->>'started_at'*1000,m.created_at*1000,$now),s.observation->>'started_at' IS NULL,
    json_object('type','received','input',p.id,'task',t.id,'run',s.observation->>'run_id','watch',coalesce(d.watch_id,p.payload->>'watch_id'),'route',CASE WHEN d.watch_id IS NOT NULL AND d.watch_id!=p.payload->>'watch_id' THEN p.payload->>'watch_id' END,'fact',p.payload->>'fact_id','sha',p.payload->'fact'->>'head_sha','url',coalesce(p.payload->'fact'->>'url',p.payload->'comment'->>'url'),'agent',a.contract->'placement'->'agent'->>'id')
FROM runner_run_events s
JOIN tasks t ON t.id=s.observation->>'task_id'
JOIN json_each(s.observation,'$.input_ids') input
JOIN issue_inputs p ON p.id=input.value AND p.task_id=t.id
LEFT JOIN external_deliveries d ON d.id=p.id
JOIN runner_assignments a ON a.id=s.observation->>'assignment_id'
LEFT JOIN issue_messages m ON m.id=s.observation->>'run_id' AND m.kind='run'
WHERE $row AND s.observation->>'thread_id' IS NOT NULL AND s.observation->>'turn_id' IS NOT NULL AND s.observation->'phase'->>'state'='started';

-- source issue_input_steers steer_received receipt_id
SELECT 'activity',json_array('steer_received',s.input_id,s.run_id),t.issue_id,'issue_input_steers',
    s.received_ms,1,
    json_object('type','steer_received','input',s.input_id,'run',s.run_id,'task',t.id,'record',s.receipt_id)
FROM issue_input_steers s
JOIN task_runs r ON r.id=s.run_id JOIN tasks t ON t.id=r.task_id
WHERE $row AND s.receipt_id IS NOT NULL;

-- source issue_title_changes rename
SELECT 'activity',json_array('rename',s.seq),s.issue_id,'issue_title_changes',
    s.changed_at*1000,1,
    json_object('type','rename','operation',s.operation_id,'agent',s.agent_id,'old_title',s.old_title,'new_title',s.new_title,'sequence',s.seq)
FROM issue_title_changes s
WHERE $row AND s.old_title<>s.new_title;

-- source external_watches watch
SELECT 'activity',json_array('watch',s.id),s.issue_id,'external_watches',
    $now,1,
    json_object('type','watch','watch',s.id,'task',s.task_id,'run',op.operation->>'run_id','mode',s.mode,'event',s.condition->>'event','state',s.condition->>'state','url',s.url,'sha',s.condition->>'head_sha','check',s.condition->>'check','build',s.condition->>'run_id')
FROM external_watches s
LEFT JOIN runner_operations op ON op.id=s.id
WHERE $row;

-- source external_watches withdraw state
SELECT 'activity',json_array('withdraw',s.id),s.issue_id,'external_watches',
    $now,1,
    json_object('type','withdraw','watch',s.id,'task',s.task_id,'url',s.url)
FROM external_watches s
WHERE $row AND s.state='withdrawn';

-- source external_deliveries match
SELECT 'activity',json_array('match',s.id),w.issue_id,'external_deliveries',
    $now,1,
    json_object('type',CASE WHEN f.fact->>'cq_node' IS NULL THEN 'match' ELSE 'cq_progress' END,'input',s.id,'watch',s.watch_id,'task',w.task_id,'fact',s.fact_id,'sha',f.fact->>'head_sha','url',w.url)
FROM external_deliveries s
JOIN external_watches w ON w.id=s.watch_id JOIN external_facts f ON f.id=s.fact_id
WHERE $row;

-- source owner_timers timer
SELECT 'activity',json_array('timer',s.id),t.issue_id,'owner_timers',
    $now,1,
    json_object('type','timer','watch',s.id,'task',s.task_id,'deadline',s.timer->>'due_at','reason',s.timer->>'reason')
FROM owner_timers s
JOIN tasks t ON t.id=s.task_id
WHERE $row;

-- source owner_timers timer_state state
SELECT 'activity',json_array('timer_state',s.id,s.state),t.issue_id,'owner_timers',
    CASE WHEN s.state='fired' THEN s.fired_ms ELSE $now END,1,
    json_object('type','timer_state','watch',s.id,'task',s.task_id,'state',s.state,'reason',s.timer->>'reason')
FROM owner_timers s
JOIN tasks t ON t.id=s.task_id
WHERE $row AND s.state!='active';

-- source owner_timers timer_prior_fire history
SELECT 'activity',json_array('timer_state',s.id,'fired'),t.issue_id,'owner_timers',
    s.fired_ms,1,
    json_object('type','timer_state','watch',s.id,'task',s.task_id,'state','fired','reason',s.timer->>'reason')
FROM owner_timers s JOIN tasks t ON t.id=s.task_id
WHERE $row AND s.state='withdrawn' AND s.fired_ms IS NOT NULL;

-- source codebase_comment_links legacy_link_time history
SELECT 'activity',json_array('pull_link',s.issue_id,s.url),s.issue_id,'codebase_comment_links',
    s.linked_at_ms,1,json_object('type','pull_link','url',s.url)
FROM codebase_comment_links s WHERE $row AND s.linked_at_ms IS NOT NULL;

-- source issue_pulls pull_link
SELECT 'activity',json_array('pull_link',s.issue_id,s.url),s.issue_id,'issue_pulls',
    $now,1,
    json_object('type','pull_link','url',s.url)
FROM issue_pulls s
WHERE $row;

-- source external_facts external
SELECT 'input',json_array(CASE WHEN s.fact->>'event'='cq' THEN 'cq' WHEN s.url LIKE 'https://code.byted.org/%' THEN 'codebase_pull' ELSE 'github' END,s.id),links.issue_id,'external_facts',
    s.observed_at*1000,1,
    json_object('type','external','fact',s.id,'url',s.url,'event',s.fact->>'event','state',s.fact->>'state','sha',s.fact->>'head_sha','check',s.fact->>'check','build',s.fact->>'run_id','cq_node',s.fact->'cq_node','reason',CASE WHEN s.error IS NOT NULL THEN '外部平台观察失败' END)
FROM external_facts s
JOIN activity_external_objects links ON links.url=s.url
WHERE $row;

-- source codebase_comment_sightings comment
SELECT 'input',json_array('codebase',s.url,f.fact->>'source',f.fact->>'id'),s.issue_id,'codebase_comment_sightings',
    unixepoch(f.fact->>'created_at')*1000,0,
    json_object('type','comment','comment_key',s.comment_key,'url',s.url)
FROM codebase_comment_sightings s
JOIN codebase_comment_facts f ON f.url=s.url AND f.comment_key=s.comment_key
WHERE $row;

-- source mr_state_links mr_baseline baseline
SELECT 'activity',json_array('mr_baseline',s.watch_id),s.issue_id,'mr_state_links',
    $now,1,
    json_object('type','mr_baseline','url',s.url,'state',s.baseline)
FROM mr_state_links s
WHERE $row AND s.baseline IS NOT NULL;

-- source issue_reports report
SELECT 'activity',json_array('report',s.id),s.issue_id,'issue_reports',
    $now,1,
    json_object('type','report','report',s.id,'summary',s.summary,'run',op.operation->>'run_id')
FROM issue_reports s
LEFT JOIN runner_operations op ON op.id=s.id
WHERE $row;

-- source artifacts artifact
SELECT 'activity',json_array('artifact',s.id),s.issue_id,'artifacts',
    $now,1,
    json_object('type','artifact','artifact',s.id,'name',s.name,'task',s.task_id,'bytes',s.bytes)
FROM artifacts s
WHERE $row;

-- source artifacts file_ready available
SELECT 'input',s.id,s.issue_id,'artifacts',
    $now,1,
    json_object('type','file_ready','artifact',s.id,'name',s.name,'task',s.task_id)
FROM artifacts s
WHERE $row AND s.available=1;

-- source attentions attention
SELECT 'input',s.id,s.issue_id,'attentions',
    $now,1,
    json_object('type','attention','attention',s.id,'task',s.task_id,'question',s.request->>'question')
FROM attentions s
WHERE $row;

-- source attentions answer answer
SELECT 'activity',json_array('answer',s.id),s.issue_id,'attentions',
    coalesce(m.created_at*1000,$now),1,
    json_object('type','answer','attention',s.id,'task',s.task_id,'answer',s.answer,'input',s.answer_input_id)
FROM attentions s
LEFT JOIN chat_messages m ON m.seq=s.answer_seq
WHERE $row AND s.answer IS NOT NULL AND NOT EXISTS(SELECT 1 FROM issue_delivery_inputs x WHERE x.input_id=s.answer_input_id);

-- source proposal_versions proposal
SELECT 'activity',json_array('proposal',s.attention_id,s.version),a.issue_id,'proposal_versions',
    s.updated_at*1000,1,
    json_object('type','proposal','attention',s.attention_id,'version',s.version,'report',s.report_id,'action',s.action)
FROM proposal_versions s
JOIN attentions a ON a.id=s.attention_id
WHERE $row;

-- source issue_reviews review
SELECT 'activity',json_array('review',s.operation_id),s.issue_id,'issue_reviews',
    $now,1,
    json_object('type','review','operation',s.operation_id,'run',s.run_id,'candidate',op.operation->'action'->'review'->>'candidate','scope',op.operation->'action'->'review'->>'scope','conclusion',op.operation->'action'->'review'->>'conclusion')
FROM issue_reviews s
JOIN runner_operations op ON op.id=s.operation_id
WHERE $row AND op.operation->'action'->>'kind'='record_review';

-- source tend_reviews review_round
SELECT CASE WHEN EXISTS(SELECT 1 FROM child_dispatches c WHERE c.operation_id=s.request_id) THEN 'message' ELSE 'input' END,s.request_id,s.author_issue_id,'tend_reviews',
    $now,1,
    json_object('type','review_round','operation',s.request_id,'candidate',s.candidate,'scope',s.scope,'task',s.review_task_id,'target',s.review_issue_id)
FROM tend_reviews s
WHERE $row;

-- source issue_admission_operations admission
SELECT 'activity',json_array('admission',s.actor,s.id),s.issue_id,'issue_admission_operations',
    $now,1,
    json_object('type','admission','actor',s.actor,'action',s.action,'operation',s.id)
FROM issue_admission_operations s
WHERE $row;

-- source issue_group_operations group
SELECT 'activity',json_array('group',s.id),s.issue_id,'issue_group_operations',
    $now,1,
    json_object('type','group','operation',s.id,'action',s.action,'binding',s.binding)
FROM issue_group_operations s
WHERE $row;

-- source issue_report_publications published
SELECT 'activity',json_array('published',s.message_id,s.report_id),r.issue_id,'issue_report_publications',
    m.created_at*1000,1,json_object('type','published','report',r.id,'chat',m.chat_id,'message',m.id)
FROM issue_report_publications s JOIN issue_reports r ON r.id=s.report_id
JOIN chat_messages m ON m.id=s.message_id WHERE $row;

-- source report_revisions revision
SELECT 'activity',json_array('revision',s.report_id),r.issue_id,'report_revisions',
    m.created_at*1000,1,json_object('type','revision','report',r.id,'prior_report',s.previous_report_id,'message',m.id,'chat',m.chat_id)
FROM report_revisions s JOIN issue_reports r ON r.id=s.report_id
JOIN chat_messages m ON m.id=s.message_id WHERE $row;

-- source attentions decision_route question_seq
SELECT 'activity',json_array('decision_route',s.id),s.issue_id,'attentions',m.created_at*1000,1,
    json_object('type','decision_route','attention',s.id,'message',m.id,'chat',m.chat_id)
FROM attentions s JOIN chat_messages m ON m.seq=s.question_seq WHERE $row;

-- source issue_group_bindings group_state state
SELECT 'activity',json_array('group_state',s.id,s.state),s.issue_id,'issue_group_bindings',$now,1,
    json_object('type','group_state','state',s.state,'binding',s.id,'chat',s.chat_id)
FROM issue_group_bindings s WHERE $row;

-- source pull_discoveries lookup state
SELECT 'activity',json_array('lookup',s.operation_id,s.state),s.issue_id,'pull_discoveries',$now,1,
    json_object('type','lookup','state',s.state,'task',s.task_id,'operation',s.operation_id)
FROM pull_discoveries s WHERE $row;

-- source runner_operations close_request
SELECT 'input',s.id,t.issue_id,'runner_operations',$now,1,
    json_object('type','close_request','operation',s.id,'task',t.id,'run',s.operation->>'run_id',
        'summary',s.operation->'action'->>'summary','agent',a.contract->'placement'->'agent'->>'id')
FROM runner_operations s JOIN runner_assignments a ON a.id=s.operation->>'assignment_id' AND a.runner_id=s.runner_id
JOIN tasks t ON t.id=a.task_id WHERE $row AND s.operation->'action'->>'kind'='close_issue';

-- source issue_reviews observation
SELECT 'activity',json_array('observation',s.operation_id),s.issue_id,'issue_reviews',$now,1,
    json_object('type','observation','operation',s.operation_id,'run',s.run_id,
        'action',op.operation->'action'->'observation'->>'tool','state',op.operation->'action'->'observation'->>'status')
FROM issue_reviews s JOIN runner_operations op ON op.id=s.operation_id
WHERE $row AND op.operation->'action'->>'kind'='observe_subagent';

-- source runner_handoff_proofs handoff
SELECT 'activity',json_array('handoff',s.id),t.issue_id,'runner_handoff_proofs',$now,1,
    json_object('type','handoff','record',s.id,'task',t.id,'assignment',s.proof->>'assignment_id',
        'from_runner',s.predecessor,'to_runner',s.proof->>'successor','state',s.proof->'context'->>'phase')
FROM runner_handoff_proofs s JOIN tasks t ON t.id=s.proof->>'task_id' WHERE $row;

-- source runner_run_events branch
SELECT 'activity',json_array('branch',t.id,b.value->>'repo_id',b.value->>'branch',b.value->>'head_repository'),t.issue_id,
    'runner_run_events',$now,1,json_object('type','branch','task',t.id,'run',s.observation->>'run_id',
    'repository',b.value->>'head_repository','branch',b.value->>'branch')
FROM runner_run_events s JOIN tasks t ON t.id=s.observation->>'task_id'
JOIN json_each(s.observation,'$.branches') b WHERE $row AND b.value->>'branch' IS NOT NULL;

-- source workspace_reclaims reclaim
SELECT 'activity',json_array('reclaim',s.id),s.issue_id,'workspace_reclaims',$now,1,
    json_object('type','reclaim','operation',s.id,'runner',s.runner_id)
FROM workspace_reclaims s WHERE $row;

-- source workspace_reclaims reclaimed receipt
SELECT 'activity',json_array('reclaimed',s.id),s.issue_id,'workspace_reclaims',$now,1,
    json_object('type','reclaimed','operation',s.id,'runner',s.runner_id,
        'state',CASE WHEN s.receipt->>'error' IS NULL THEN 'completed' ELSE 'failed' END)
FROM workspace_reclaims s WHERE $row AND s.receipt IS NOT NULL;

-- source issue_group_outbox group_delivery provider_id
SELECT 'activity',json_array('group_delivery',s.seq),b.issue_id,'issue_group_outbox',$now,1,
    json_object('type','group_delivery','record',s.source,'action',s.kind,'binding',s.binding,'message',s.provider_id)
FROM issue_group_outbox s JOIN issue_group_bindings b ON b.id=s.binding WHERE $row AND s.provider_id IS NOT NULL;

-- source router_inputs router_queue
SELECT 'activity',json_array('router_queue',s.seq),coalesce(r.issue_id,a.issue_id),'router_inputs',$now,1,
    json_object('type','router_queue','record',s.seq,'report',r.id,'attention',a.id,'chat',s.chat_id)
FROM router_inputs s LEFT JOIN issue_reports r ON r.id=s.report_id LEFT JOIN attentions a ON a.id=s.attention_id
WHERE $row AND coalesce(r.issue_id,a.issue_id) IS NOT NULL;

-- source pulls pull_snapshot history
SELECT 'activity',json_array('pull_snapshot',s.url),o.issue_id,'pulls',s.observed_at*1000,1,
    json_object('type','pull_snapshot','url',s.url,'title',s.facts->>'title','draft',s.facts->>'draft',
        'state',s.facts->>'state','sha',s.facts->>'head_sha','branch',s.facts->>'head_branch',
        'repository',s.facts->>'head_repository','merge_sha',s.facts->>'merge_commit_sha')
FROM pulls s JOIN activity_external_objects o ON o.url=s.url WHERE $row AND s.facts IS NOT NULL;

-- source runner_run_events legacy_run_start history
SELECT 'activity',json_array('run_start',s.observation->>'run_id'),t.issue_id,'runner_run_events',
    s.observation->>'started_at'*1000,0,json_object('type','run_start','record',s.id,'task',t.id,
    'run',s.observation->>'run_id','assignment',s.observation->>'assignment_id')
FROM runner_run_events s JOIN tasks t ON t.id=s.observation->>'task_id'
WHERE $row AND s.observation->'phase'->>'state'='started' AND NOT EXISTS(
    SELECT 1 FROM issue_messages m WHERE m.id=s.observation->>'run_id' AND m.kind='run');

-- source external_route_deliveries router_handoff
SELECT 'activity',json_array('router_handoff',s.id),s.origin_issue,'external_route_deliveries',$now,1,
    json_object('type','router_handoff','record',s.id,'route',s.route_id,'fact',s.fact_id,'batch',s.batch_id,
        'url',f.url,'sha',f.fact->>'head_sha','chat',b.chat_id)
FROM external_route_deliveries s JOIN external_facts f ON f.id=s.fact_id
JOIN external_route_batches b ON b.id=s.batch_id WHERE $row AND s.origin_issue IS NOT NULL;

-- source router_inputs router_external
SELECT DISTINCT 'activity',json_array('router_external',s.seq),d.origin_issue,'router_inputs',
    coalesce(b.released_at*1000,$now),1,json_object('type','router_queue','batch',s.external_batch,'chat',s.chat_id,'record',s.seq)
FROM router_inputs s JOIN external_route_deliveries d ON d.batch_id=s.external_batch
JOIN external_route_batches b ON b.id=s.external_batch WHERE $row AND d.origin_issue IS NOT NULL;

-- source task_controls steer_result state
SELECT 'activity',json_array('steer_result',s.id,s.state),t.issue_id,'task_controls',$now,1,
    json_object('type','steer_result','control',s.id,'task',t.id,'run',s.run_id,'state',s.state,
        'original_anchor','delivery-'||e.seq)
FROM task_controls s JOIN tasks t ON t.id=s.task_id
LEFT JOIN issue_delivery_entries e ON e.kind='steer' AND e.source_key=s.id
WHERE $row AND s.action->>'kind'='steer' AND s.state IN ('delivered','undelivered','unknown','queued');
