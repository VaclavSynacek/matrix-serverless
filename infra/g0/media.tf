resource "aws_s3_bucket" "media_probe" {
  bucket        = "matrix-g0-media-${data.aws_caller_identity.current.account_id}"
  force_destroy = true
}
resource "aws_s3_bucket_public_access_block" "media_probe" {
  bucket                  = aws_s3_bucket.media_probe.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}
resource "aws_s3_bucket_lifecycle_configuration" "media_probe" {
  bucket = aws_s3_bucket.media_probe.id
  rule {
    id     = "abort-disposable-probes"
    status = "Enabled"
    filter { prefix = "probe/" }
    abort_incomplete_multipart_upload { days_after_initiation = 1 }
    expiration { days = 1 }
  }
  rule {
    id     = "abort-client-media-multipart"
    status = "Enabled"
    filter { prefix = "matrix-media/" }
    abort_incomplete_multipart_upload { days_after_initiation = 1 }
  }
}
resource "aws_iam_role_policy" "media_probe" {
  role = aws_iam_role.web.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [{
    Effect = "Allow", Action = ["s3:PutObject", "s3:GetObject", "s3:AbortMultipartUpload"], Resource = "${aws_s3_bucket.media_probe.arn}/probe/*"
  }] })
}
