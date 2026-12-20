-- Optional exam target date (Unix seconds UTC) on a syllabus for pre-exam pacing and sprints.
ALTER TABLE syllabi ADD COLUMN target_date INTEGER;
