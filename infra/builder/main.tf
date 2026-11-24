terraform {
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "6.74.0"
    }
  }
}
provider "aws" { region = "eu-central-1" }
data "aws_caller_identity" "current" {}
data "aws_ssm_parameter" "ami" {
  name = "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64"
}
data "aws_vpc" "default" { default = true }
resource "aws_s3_bucket" "build" {
  bucket        = "matrix-g0-build-${data.aws_caller_identity.current.account_id}"
  force_destroy = true
}
resource "aws_s3_bucket_public_access_block" "build" {
  bucket                  = aws_s3_bucket.build.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}
resource "aws_s3_object" "source" {
  bucket = aws_s3_bucket.build.id
  key    = "source/${filesha256("../../artifacts/source.tar.gz")}.tar.gz"
  source = "../../artifacts/source.tar.gz"
  etag   = filemd5("../../artifacts/source.tar.gz")
}
resource "aws_iam_role" "builder" {
  name_prefix        = "matrix-g0-builder-"
  assume_role_policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Principal = { Service = "ec2.amazonaws.com" }, Action = "sts:AssumeRole" }] })
}
resource "aws_iam_role_policy" "builder" {
  role = aws_iam_role.builder.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [
    { Effect = "Allow", Action = ["s3:GetObject"], Resource = aws_s3_object.source.arn },
    { Effect = "Allow", Action = ["s3:PutObject"], Resource = "${aws_s3_bucket.build.arn}/results/*" }
  ] })
}
resource "aws_iam_instance_profile" "builder" { role = aws_iam_role.builder.name }
resource "aws_security_group" "builder" {
  name_prefix = "matrix-g0-builder-"
  vpc_id      = data.aws_vpc.default.id
  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }
}
resource "aws_instance" "builder" {
  ami                                  = data.aws_ssm_parameter.ami.value
  instance_type                        = "t4g.large"
  subnet_id                            = "subnet-050f22fb4911a9f69"
  associate_public_ip_address          = true
  vpc_security_group_ids               = [aws_security_group.builder.id]
  iam_instance_profile                 = aws_iam_instance_profile.builder.name
  instance_initiated_shutdown_behavior = "stop"
  user_data_replace_on_change          = true
  metadata_options { http_tokens = "required" }
  root_block_device {
    volume_size = 24
    encrypted   = true
  }
  user_data = templatefile("build.sh.tftpl", {
    bucket        = aws_s3_bucket.build.id
    source_key    = aws_s3_object.source.key
    source_digest = filesha256("../../artifacts/source.tar.gz")
  })
  tags       = { Name = "matrix-g0-arm-builder" }
  depends_on = [aws_iam_role_policy.builder]
}
output "bucket" { value = aws_s3_bucket.build.id }
output "instance_id" { value = aws_instance.builder.id }
