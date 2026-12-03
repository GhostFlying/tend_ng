SELECT 'activity',json_array('message_enqueued',s.input_id),s.target_issue,'issue_delivery_inputs',
    s.enqueued_ms,1,json_object('type','message_enqueued','input',s.input_id,'task',s.enqueued_task)
FROM issue_delivery_inputs s JOIN issue_inputs p ON p.id=s.input_id
WHERE $row AND p.payload->>'kind'='issue_message' AND s.enqueued_ms IS NOT NULL;
