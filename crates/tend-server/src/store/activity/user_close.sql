-- source issue_user_closures user_closed
SELECT 'activity',json_array('user_closed',s.id),s.issue_id,'issue_user_closures',
    s.recorded_ms,0,
    json_object('type','user_closed','actor','你','operation',s.id,'attention',s.review_attention_id)
FROM issue_user_closures s
WHERE $row;
