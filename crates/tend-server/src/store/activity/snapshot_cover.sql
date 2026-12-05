CREATE TRIGGER activity_cover_lifetime INSTEAD OF INSERT ON activity_index_lifetime BEGIN
    INSERT INTO activity_snapshot_blocks(version,level,block,issue,pinned,at_ms,received,entry)
    WITH RECURSIVE levels(level,lo,hi) AS (
        SELECT 0,NEW.version,NEW.until_version-1
        UNION ALL
        SELECT level+1,(lo>>1)+(lo&1),(hi-1)>>1 FROM levels
        WHERE (hi IS NULL AND lo>1) OR lo<hi
    ), blocks(level,block) AS (
        -- Peel off unpaired endpoints before combining pairs at the next level.
        SELECT level,lo FROM levels WHERE (lo&1)=1 AND (lo<=hi OR (hi IS NULL AND lo>1))
        UNION ALL SELECT level,hi FROM levels WHERE lo<=hi AND (hi&1)=0
        -- Block zero represents [2^level, infinity). This keeps the storage
        -- for an open lifetime logarithmic in its birth version.
        UNION ALL SELECT level,0 FROM levels WHERE hi IS NULL AND lo=1
    )
    SELECT NEW.version,level,block,NEW.issue,NEW.pinned,NEW.at_ms,NEW.received,NEW.entry FROM blocks;
END;
