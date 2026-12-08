-- source workspace_preparations workspace_preparation snapshot
SELECT 'activity',json_array('workspace_preparation',s.attempt),t.issue_id,'workspace_preparations',
    s.snapshot->>'started_ms',0,
    json_object('type','workspace_preparation','attempt',s.attempt,'assignment',a.id,'run',s.run_id,'task',t.id,
        'agent',a.contract->'placement'->'agent'->>'id','state',s.snapshot->>'status',
        'repository',s.snapshot->>'repo_id','phase',s.snapshot->>'phase','elapsed_ms',s.snapshot->>'elapsed_ms')
FROM workspace_preparations s JOIN runner_assignments a ON a.id=s.assignment_id JOIN tasks t ON t.id=a.task_id
WHERE $row;
